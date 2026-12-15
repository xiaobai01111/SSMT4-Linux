//! CLI 和受限窗口共用同一离线执行器，早于 Config/Database 打开；普通页面拿不到载荷。
mod archive;
mod browser_check;
mod interactive;
mod safe_repair;

use super::{browser, diagnostic_report, fixed::Store, invalid, objects, plan, portable_settings, scan, session};
use crate::server::filesystem::locations;
use serde_json::Value;
use std::{
    ffi::OsString,
    io::{self, Read, Write},
};

/// 只有导出接受宿主选定的目录；浏览器子命令另有档案授权。
pub fn ui_metadata(args: &[OsString], input: impl Read, out: impl Write) -> io::Result<()> {
    let parts = args.iter().map(|s| s.to_str().ok_or_else(|| invalid("参数不是 UTF-8"))).collect::<io::Result<Vec<_>>>()?;
    if matches!(parts.first().copied(), Some("browser-source-target" | "browser-source-result")) {
        return serde_json::to_writer(out, &browser::source_command(&parts, input)).map_err(Into::into);
    }
    if parts.first().is_some_and(|s| s.starts_with("browser-")) {
        return browser::command(args, input, out);
    }
    if let ["check-interactive", flags @ ..] = parts.as_slice() {
        return interactive::check(browser_available(flags)?, input, out);
    }
    // 普通命令返回独立 JSON；交互检查已在上面接管输入和输出。
    let reply = dispatch(&parts, input)?;
    serde_json::to_writer(out, &reply).map_err(Into::into)
}

fn dispatch(parts: &[&str], input: impl Read) -> io::Result<Value> {
    match parts {
        ["diagnostic-report"] => diagnostic_report::preview(),
        ["export-report"] => diagnostic_report::export(input),
        ["diagnostic-preview"] => diagnostic_report::window_preview(),
        ["diagnostic-save"] => diagnostic_report::window_save(input),
        [action] if action.starts_with("portable-") => portable(action, input),
        _ => recovery(parts, input),
    }
}

// 便携设置的命令行接口保持原样，桌面请求由独立的操作白名单校验。
fn portable(action: &str, input: impl Read) -> io::Result<Value> {
    match action {
        "portable-export" => portable_settings::export(),
        "portable-inspect" | "portable-preview" => portable_settings::inspect(input, action == "portable-preview"),
        "portable-restore" => portable_settings::restore(input),
        _ => portable_settings::desktop::handle(action, input),
    }
}

// 写入选择和实际应用是不同动作；只有后者须先取得独占布局租约。
fn recovery(parts: &[&str], input: impl Read) -> io::Result<Value> {
    match parts {
        ["rebuild", flags @ ..] => queue(input.take(1_048_577), browser_available(flags)?, plan::rebuild),
        ["rebuild-browser-profile"] => queue(input.take(1_048_577), true, plan::rebuild_profile),
        ["plan", flags @ ..] => queue(input.take(1_048_577), browser_available(flags)?, plan::select),
        ["check-browser-offline"] => browser_check::run(),
        _ => repairs(parts),
    }
}

// 派生修复和独立取证不接收计划载荷，也不进入计划排队流程。
fn repairs(parts: &[&str]) -> io::Result<Value> {
    match parts {
        ["safe-repair"] => safe_repair::run(),
        ["repair-game-evidence", key, report] => super::game_archive::run(key, report),
        _ => control(parts),
    }
}

fn control(parts: &[&str]) -> io::Result<Value> {
    match parts {
        ["cancel"] => cancel(),
        ["apply"] => locations::exclusive(|| browser::maintenance(apply)),
        ["migrate-volume", uuid] => migrate_volume(uuid),
        _ => inspect(parts),
    }
}
// 旧设备号已失效时只允许显式离线操作，不能从 UI 的一次“重新校验”推导换卷授权。
fn migrate_volume(uuid: &str) -> io::Result<Value> {
    // 卷迁移须提供独立核验的见证，而非页面恢复计划的对象键。
    let original = uuid::Uuid::parse_str(uuid).map_err(|_| invalid("请提供独立核实的原文件系统 UUID"))?;
    locations::exclusive(|| {
        Store::checked_for_upgrade(original)?.ok_or_else(|| invalid("尚未建立可信恢复库"))?;
        Ok(serde_json::json!({"verified": true}))
    })
}

fn inspect(parts: &[&str]) -> io::Result<Value> {
    // 重启只读取当下待办，不能用页面此前持有的状态回执直接触发。
    if parts == ["restart"] {
        return status().map(locations::restart_reply);
    }
    match parts {
        ["status"] => status(),
        ["check", flags @ ..] => check(browser_available(flags)?),
        ["history", args @ ..] if args.len() <= 1 => archive::page(args.first().copied()),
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
        self.snapshot_between(store, || Ok(()))
    }

    fn snapshot_between(&self, store: &Store, checkpoint: impl FnMut() -> io::Result<()>) -> io::Result<scan::Report> {
        objects::check_index(&store.db)?;
        scan::build(store, self.capture_between(checkpoint)?)
    }

    fn capture(&self) -> io::Result<super::Snapshot> {
        self.capture_between(|| Ok(()))
    }

    fn capture_between(&self, checkpoint: impl FnMut() -> io::Result<()>) -> io::Result<super::Snapshot> {
        let mut snapshot = scan::capture_between(self.browser_available, checkpoint)?;
        if !self.exclusive {
            // 仅将已知是运行写者暂持锁的域推迟，其他读错仍是真异常。
            snapshot.deferred.append(&mut snapshot.contended);
        }
        Ok(snapshot)
    }

    fn with_snapshot<T>(&self, complete: impl FnOnce(&mut Store, scan::Report) -> io::Result<T>) -> io::Result<T> {
        let mut store = required()?;
        let report = self.snapshot(&store)?;
        complete(&mut store, report)
    }
}

/// 无活动窗口才允许打开原 Chromium 档案；在线只消费严格读数，不另起写者。
fn observe<T>(browser_available: bool, complete: impl FnOnce(&mut Store, scan::Report) -> io::Result<T>) -> io::Result<T> {
    with_observer(browser_available, |source| source.with_snapshot(complete))
}

fn with_observer<T>(browser_available: bool, inspect: impl FnOnce(Observation) -> io::Result<T>) -> io::Result<T> {
    locations::observe(|exclusive| {
        let run = || inspect(Observation { browser_available, exclusive });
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
    let complete = |store: &mut Store, report| {
        submit(store, report, req)?;
        session::current(store)?.ok_or_else(|| invalid("尚未完成启动校验"))
    };
    with_observer(browser, |source| {
        let mut store = required()?;
        let compare_archive = browser && session::browser_offline_report(&store)?;
        if !compare_archive {
            let report = source.snapshot(&store)?;
            return complete(&mut store, report);
        }
        // 独占检查不授权恢复。再次读取同一档案，由已有选择校验确认报告未过期。
        browser::archive_check(&mut store, |store, profile| {
            let report = source.snapshot(store)?;
            profile.verify_handoff()?;
            complete(store, report)
        })
    })
}
// 取消也写入恢复库；共享布局租约保证不会和独占执行器交叉发布。
fn cancel() -> io::Result<Value> {
    let _lease = locations::storage_session(false)?;
    let mut store = required()?;
    plan::cancel(&mut store)?;
    session::current(&store)?.ok_or_else(|| invalid("启动报告缺失"))
}
// 执行待办前重新采集现场，不能直接使用选择时显示的报告。
fn apply() -> io::Result<Value> {
    let source = Observation { browser_available: true, exclusive: true };
    source.with_snapshot(|store, report| {
        plan::apply(store, &report)?;
        // 全量回读完成再返回成功，不能把部分跨卷发布当成整批生效。
        let readback = source.snapshot(store)?;
        session::publish(store, &readback)
    })
}
// 普通状态不打开 Chromium。仅带资源争用的缓存报告在锁空闲后需要重新对比。
fn status() -> io::Result<Value> {
    let cached = required().and_then(|store| {
        objects::check_index(&store.db)?;
        let Some(value) = session::current(&store)? else { return Ok(None) };
        let refreshed = session::refresh_busy(&store, &value, |exclusive| Observation { browser_available: true, exclusive }.capture())?;
        Ok(Some(refreshed.unwrap_or(value)))
    });
    match cached {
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
