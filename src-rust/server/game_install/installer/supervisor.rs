//! 监督助手的 stdin 继承同一把 flock；宿主重启后只能观察，不拥有向导的生杀权。

use super::{
    attempt::{self, Attempt},
    bad, directory, evidence,
    media::{self, Bound},
    runtime,
};
use crate::server::{
    filesystem::{descriptor, locations::storage_session},
    game_install::{container_logs, deploy::Deployment, layout, manifest::Plan},
};
use std::{
    ffi::OsString,
    fs::File,
    io,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    thread,
};

pub(super) const FLAG: &str = "--ssmt4-game-installer-supervisor";

fn task_id(arg: Option<OsString>) -> io::Result<i64> {
    let raw = arg.and_then(|s| s.into_string().ok()).ok_or_else(|| bad("缺少监督任务编号"))?;
    let id = raw.parse::<i64>().map_err(|_| bad("监督任务编号不是十进制整数"))?;
    // CLI 表示与目录名一一对应，排除带符号、前导零等同义名称。
    if id <= 0 || raw != id.to_string() {
        return Err(bad("监督任务编号不是规范正整数"));
    }
    Ok(id)
}

pub(super) fn arguments(mut args: impl Iterator<Item = OsString>) -> io::Result<(i64, String)> {
    let id = task_id(args.next())?;
    let token = args.next().and_then(|s| s.into_string().ok()).ok_or_else(|| bad("监督尝试无效"))?;
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) || args.next().is_some() {
        return Err(bad("监督参数无效"));
    }
    Ok((id, token))
}

// 选择任务的运行目录不能改变固定可执行文件的最终名称。
fn named_image(image: &Path, cwd: &Path, setup: &str) -> bool {
    image.parent() == Some(cwd) && image.file_name() == Path::new(setup).file_name()
}

pub(super) fn spawn(id: i64, token: &str, lease: File) -> io::Result<()> {
    // 进程组与宿主分离，不安装 parent-death 信号；桌面退出也不会掐断交互向导。
    let mut command = Command::new("/proc/self/exe");
    // 只传本次宿主实际选中的工作树，不让继承的旧环境把生产安装导向开发库。
    command.env_remove(crate::RESOURCE_ENV);
    if let Some(root) = crate::development_resources() {
        command.env(crate::RESOURCE_ENV, root);
    }
    let mut child = command
        .args([FLAG, &id.to_string(), token])
        .stdin(Stdio::from(lease))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    // 宿主仍在线时回收已结束的直接子进程；宿主死亡则由系统接管。
    thread::Builder::new().name("installer-reaper".into()).spawn(move || child.wait())?;
    Ok(())
}

// 执行者在活动根取得独立共享租约，直到退出回执已同步，存储迁移才可取得独占租约。
pub(super) fn run(id: i64, token: &str) -> io::Result<()> {
    crate::server::development::select_installer_resources();
    let _layout = storage_session(false)?;
    let dirs = crate::server::filesystem::UserDirs::current()?;
    let data = dirs.open_data_dir()?;
    dirs.open_config_dir(&data)?;
    let task = directory(id)?;
    let lease = attempt::inherited(&task)?;
    let attempt = Attempt::required(&task, token)?;
    attempt::consume(&task, token)?;
    // 即使无法启动也提供同一尝试的错误回执；写回执失败则恢复端必报中断。
    let mut warning = None;
    let result = launch((id, &mut warning), &attempt, (&task, &lease));
    attempt.finish(&task, (result, warning))
}

fn launch((id, warning): (i64, &mut Option<String>), attempt: &Attempt, held: (&File, &File)) -> io::Result<i32> {
    // 新进程从锁保护的任务目录重载冻结计划及已确认的安装现场。
    let plan = Plan::load(held.0, &attempt.sha)?;
    let deploy = Deployment::open(id, &plan, &attempt.sha)?;
    let roots = (deploy.media()?, deploy.reserved()?);
    let data = evidence(held.0, &attempt.sha)?;
    let bound = data.bind((&roots.0, &roots.1), &plan)?;
    let (umu, proton) = runtime::selected(&attempt.runtime)?;
    let paths = layout::paths(id, &plan.folder)?;
    // G: 只映射到本次正式任务，绑定后的 Prefix 必须仍是公开布局里的那一个。
    if media::bound_path(&bound.prefix)? != paths.prefix {
        return Err(bad("最终 Prefix 的绑定已改变"));
    }
    media::map_drive(&bound.prefix)?;
    let code = run_umu((&umu, &proton), (&bound, &data.setup), (id, held.1, warning))?;
    // 只有此执行者亲眼观察到正常退出，才可为此次向导写产物基线；宿主重启只重放回执。
    if code == 0 {
        deploy.capture_installer_product()?;
    }
    Ok(code)
}

fn run_umu(runtime: (&Path, &Path), media: (&Bound, &str), task: (i64, &File, &mut Option<String>)) -> io::Result<i32> {
    let (bound, setup) = media;
    let image = media::bound_path(&bound.setup)?;
    let cwd = media::bound_path(&bound.cwd)?;
    // 目录移动仍可能保留 inode；兼容层读取相邻介质需要能解析到原位置。
    bound.unchanged()?;
    if !named_image(&image, &cwd, setup) {
        return Err(bad("已验安装器或相邻介质位置已改变"));
    }
    // 保留目录和文件 FD 到兼容层完全退出；argv 保留真实的 EXE 名，以便向导按 $EXEDIR 读取相邻介质。
    let mut cmd = Command::new(runtime.0);
    cmd.arg(&image)
        .current_dir(descriptor(&bound.cwd))
        .env("WINEPREFIX", media::bound_path(&bound.prefix)?)
        .env("PROTONPATH", runtime.1)
        .env("PROTON_VERB", "waitforexitandrun")
        .env("GAMEID", "umu-default");
    // 不继承外层游戏注入的安装位置或配置标识。没有页面参数、启动前后脚本或系统 Wine 回退。
    for name in ["STEAM_COMPAT_DATA_PATH", "STEAM_COMPAT_INSTALL_PATH", "EXE", "STORE"] {
        cmd.env_remove(name);
    }
    cmd.stdin(Stdio::from(task.1.try_clone()?));
    let status = container_logs::run(task.0, cmd, task.2)?;
    // 收尾时再次比对介质，成功退出码不能掩盖运行中的绑定变化。
    bound.unchanged()?;
    if media::bound_path(&bound.setup)? != image || media::bound_path(&bound.cwd)? != cwd {
        return Err(bad("向导运行期间安装介质被换绑，未登记"));
    }
    status.code().ok_or_else(|| io::Error::other(format!("安装器因信号退出，未登记 ({status})")))
}
