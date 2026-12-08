//! 每个域之间可以停止；最后的单字节许可是发布边界。宿主消失等同不许可。
use super::{required, session, with_observer};
use serde_json::json;
use std::io::{self, Read, Write};

fn permission(input: &mut impl Read, out: &mut impl Write, marker: u8) -> io::Result<bool> {
    // 宿主必须先收到检查进度或发布请求，才能返回该检查点的许可。
    out.write_all(&[marker])?;
    out.flush()?;
    let mut answer = [0];
    match input.read_exact(&mut answer) {
        Ok(()) => Ok(answer == *b"1"),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn check(browser: bool, mut input: impl Read, mut out: impl Write) -> io::Result<()> {
    let mut cancelled = false;
    let checkpoint = |marker: u8| -> io::Result<()> {
        if permission(&mut input, &mut out, marker)? {
            return Ok(());
        }
        cancelled = true;
        Err(io::ErrorKind::Interrupted.into())
    };
    let result = publish(browser, checkpoint);
    // 仅拒绝许可归类为取消；读写错误仍返回不可用回执。
    let reply = match result {
        Ok(value) => value,
        Err(_) if cancelled => json!({"cancelled": true}),
        Err(error) => session::disabled(&error.to_string())?,
    };
    serde_json::to_writer(out, &reply).map_err(Into::into)
}

fn publish(browser: bool, mut checkpoint: impl FnMut(u8) -> io::Result<()>) -> io::Result<serde_json::Value> {
    with_observer(browser, |source| {
        // 首次许可在读库前检查，之后按领域检查，让宿主能提前结束扫描。
        checkpoint(b'.')?;
        let mut store = required()?;
        let report = source.snapshot_between(&store, || checkpoint(b'.'))?;
        // 只有最终许可才允许把本轮观察写为可信回执。
        checkpoint(b'?')?;
        session::publish(&mut store, &report)
    })
}
