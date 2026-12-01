//! CLI 和受限窗口共用同一离线执行器，早于 Config/Database 打开；普通页面拿不到载荷。
mod archive;

use super::{browser, fixed::Store, invalid, objects, plan, scan, session};
use crate::server::filesystem::locations;
use serde_json::Value;
use std::{
    ffi::OsString,
    io::{self, Read, Write},
};

/// 浏览器子命令另有档案授权；这里只接受逻辑操作和宿主生成的选择，不接受路径。
pub fn ui_metadata(args: &[OsString], input: impl Read, out: impl Write) -> io::Result<()> {
    let parts = args.iter().map(|s| s.to_str().ok_or_else(|| invalid("参数不是 UTF-8"))).collect::<io::Result<Vec<_>>>()?;
    if parts.first().is_some_and(|s| s.starts_with("browser-")) {
        return browser::command(args, input, out);
    }
    let reply = dispatch(&parts, input)?;
    serde_json::to_writer(out, &reply).map_err(Into::into)
}

// 写入选择和实际应用是不同动作；只有后者须先取得独占布局租约。
fn dispatch(parts: &[&str], input: impl Read) -> io::Result<Value> {
    if let ["rebuild", flags @ ..] = parts {
        return queue(input.take(257), browser_available(flags)?, plan::rebuild);
    }
    match parts {
        ["plan", flags @ ..] => queue(input.take(1_048_577), browser_available(flags)?, plan::select),
        ["cancel"] => cancel(),
        ["apply"] => locations::exclusive(|| browser::maintenance(apply)),
        _ => inspect(parts),
    }
}

fn inspect(parts: &[&str]) -> io::Result<Value> {
    match parts {
        ["status"] => status(),
        ["check", flags @ ..] => check(browser_available(flags)?),
        ["history"] => archive::page(None),
        ["history", cursor] => archive::page(Some(cursor)),
        _ => Err(invalid("未知元数据操作或参数无效")),
    }
}

// CLI 查询不初始化库。根目录损坏时仍要把固定恢复库的问题作为诊断返回。
fn required() -> io::Result<Store> {
    Store::existing()?.ok_or_else(|| invalid("尚未建立可信恢复库"))
}

// 降级标记只允许去掉浏览器读数，不能用来绕过宿主自身的授权。
fn browser_available(flags: &[&str]) -> io::Result<bool> {
    match flags {
        [] => Ok(true),
        ["--browser-unavailable"] => Ok(false),
        _ => Err(invalid("未知元数据操作或参数无效")),
    }
}

// 租约的类型决定可用的读源；共享观察不打开离线档案。
struct Observation {
    browser_available: bool,
    exclusive: bool,
}

impl Observation {
    fn snapshot(&self, store: &Store) -> io::Result<scan::Report> {
        objects::check(store)?;
        let mut snapshot = scan::capture_with_browser(self.browser_available)?;
        if !self.exclusive {
            // 仅将已知是运行写者暂持锁的域推迟，其他读错仍是真异常。
            snapshot.deferred.append(&mut snapshot.contended);
        }
        scan::build(store, snapshot)
    }

    fn with_snapshot<T>(&self, complete: impl FnOnce(&mut Store, scan::Report) -> io::Result<T>) -> io::Result<T> {
        let mut store = required()?;
        let report = self.snapshot(&store)?;
        complete(&mut store, report)
    }
}

/// 无活动窗口才允许打开原 Chromium 档案；在线只消费严格读数，不另起写者。
fn observe<T>(browser_available: bool, complete: impl FnOnce(&mut Store, scan::Report) -> io::Result<T>) -> io::Result<T> {
    locations::observe(|exclusive| {
        let source = Observation { browser_available, exclusive };
        let run = || source.with_snapshot(complete);
        if exclusive {
            return browser::maintenance(run);
        }
        run()
    })
}
// 选择不应用。报告里的指纹必须与本轮回读相符，才能保存重启待办。
fn queue<T: serde::de::DeserializeOwned>(
    mut input: io::Take<impl Read>,
    browser: bool,
    submit: impl FnOnce(&mut Store, scan::Report, T) -> io::Result<()>,
) -> io::Result<Value> {
    let req = serde_json::from_reader(&mut input)?;
    // 即使超长部分全部是空白，也不能把截断的输入当作有效确认。
    if input.limit() == 0 {
        return Err(invalid("恢复请求过长"));
    }
    observe(browser, |store, report| {
        submit(store, report, req)?;
        session::current(store)?.ok_or_else(|| invalid("尚未完成启动校验"))
    })
}
// 取消也写入恢复库；共享布局租约保证不会和独占执行器交叉发布。
fn cancel() -> io::Result<Value> {
    let _lease = locations::storage_session(false)?;
    let mut store = required()?;
    plan::cancel(&mut store)?;
    session::current(&store)?.ok_or_else(|| invalid("启动报告缺失"))
}
fn apply() -> io::Result<Value> {
    let source = Observation { browser_available: true, exclusive: true };
    source.with_snapshot(|store, report| {
        plan::apply(store, &report)?;
        // 全量回读完成再返回成功，不能把部分跨卷发布当成整批生效。
        let readback = source.snapshot(store)?;
        session::publish(store, &readback)
    })
}
// 状态查询已有回执就不接触 Chromium；只有从未发布报告时进行一次校验。
fn status() -> io::Result<Value> {
    match required().and_then(|s| {
        objects::check(&s)?;
        session::current(&s)
    }) {
        Ok(Some(v)) => Ok(v),
        Ok(None) => check(true),
        Err(e) => session::disabled(&e.to_string()),
    }
}
// 检查错误仍需可展示的结构化回执，受限窗口无需依赖业务库启动。
fn check(browser: bool) -> io::Result<Value> {
    let result = observe(browser, |store, report| session::publish(store, &report));
    match result {
        Ok(v) => Ok(v),
        Err(e) => session::disabled(&e.to_string()),
    }
}
