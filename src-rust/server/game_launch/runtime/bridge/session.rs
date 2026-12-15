//! 真实 DX11 会话独占临时目录。前置脚本成功后仅通知宿主，不接受路径、内容或编辑指令。
#[cfg(test)]
mod tests;

use super::*;
use crate::server::process_output;
use std::{
    fs::{File, Permissions},
    io::{PipeReader, Write},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        net::UnixListener,
    },
    thread,
    time::Duration,
};

// 只允许写入宿主新建的会话目录，不覆盖抢先占用文件名的条目。
fn private_file(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut output = File::options().write(true).mode(0o600).create_new(true).open(file)?;
    output.write_all(bytes)
}

fn publish(input: &Value) -> io::Result<()> {
    let plan = &input["plan"];
    let bridge = &plan["bridge"];
    // 始终从持有租约的进程内存读取配置。工作器无法指定另一游戏或更改优化策略。
    let verified = direct::session(plan)?;
    let ini = migoto::ini::prepare(&input["migoto"], (&verified["executable"], &plan["resolution"]))?;
    private_file(path(&bridge["ini"]), &ini)?;
    private_file(path(&bridge["path"]), &contract::encode(&verified["config"])?)
}

fn receive(listener: UnixListener, stop: PipeReader, input: &Value) -> io::Result<()> {
    // 解释器退出、前置脚本失败或用户停止会话时，关闭取消管道即可唤醒等待中的宿主。
    if process_output::stopping(&listener, &stop)? {
        return Err(error("DX11 启动前置阶段未完成。"));
    }
    let (mut client, _) = listener.accept()?;
    drop(listener);
    client.set_write_timeout(Some(Duration::from_secs(5)))?;
    // 这条连接只负责一次就绪通知。无论结果如何都不重新发布。
    let result = publish(input);
    let reply = match &result {
        Ok(()) => json!({"ready":true}),
        Err(reason) => json!({"error":reason.to_string()}),
    };
    client.write_all(&serde_json::to_vec(&reply)?)?;
    result
}

pub(super) fn reserve(root: &Path) -> io::Result<tempfile::TempDir> {
    let name = root.file_name().ok_or_else(|| error("DX11 会话目录无效。"))?;
    // 临时名在宿主计划内生成，绝不复用或清理其他进程已创建的目录。
    let owner = tempfile::Builder::new().prefix(name).rand_bytes(0).permissions(Permissions::from_mode(0o700)).tempdir_in("/tmp")?;
    if owner.path() != root {
        return Err(error("DX11 会话目录无效。"));
    }
    Ok(owner)
}

pub(in crate::server::game_launch::runtime) fn run(
    input: &Value,
    stopped: impl FnOnce() -> bool,
    execute: impl FnOnce() -> io::Result<Value>,
) -> io::Result<Value> {
    let bridge = &input["plan"]["bridge"];
    if !bridge["runtimeDir"].is_string() {
        return execute();
    }
    let root = path(&bridge["runtimeDir"]);
    let owner = reserve(root)?;
    let listener = UnixListener::bind(owner.path().join("ready.sock"))?;
    listener.set_nonblocking(true)?;
    // 取消端移入闭包，工作器意外退出时析构仍会唤醒等待线程。
    let (stop, cancel) = io::pipe()?;
    thread::scope(move |scope| {
        let service = thread::Builder::new().spawn_scoped(scope, move || receive(listener, stop, input))?;
        // 等待组内所有进程和后置脚本结束，之后才销毁私有目录。
        let outcome = execute();
        drop(cancel);
        let prepared = service.join().map_err(|_| error("DX11 会话配置未完成。"))?;
        let reply = outcome?;
        // 用户在脚本阶段正常停止时，没有就绪通知也是预期结果。
        if !stopped() {
            prepared?;
        }
        Ok(reply)
    })
}
