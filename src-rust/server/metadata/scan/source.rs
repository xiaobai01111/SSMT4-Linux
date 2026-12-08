//! 按源域采集只读快照。资源锁只在获取失败时标记，其他业务争用由调用方判定。
use super::super::{Snapshot, browser, business_db, configuration, fixed, invalid, layout, resources, roots};
use crate::server::filesystem::locations;
use std::{
    io,
    path::{Path, PathBuf},
};

type Domain = (&'static str, &'static str);
type Reader = fn(&Path, &Path, &mut Snapshot) -> io::Result<()>;
// 每个读取器的失败限定在自己的域，不能让本次宿主检查退化成一份空快照。
const NATIVE: [(Domain, Reader); 3] =
    [(("database", "schema"), read_database), (("config", "*"), configuration::capture), (resources::ROOT_SCOPE, resources::capture)];
const LAYOUT: Domain = ("layout", "active");
// 浏览器角色按来源覆盖，不能把一轮页面观测当成其他来源的读数。
const BROWSER: Domain = ("browser", "*");

fn read_database(data: &Path, config: &Path, snapshot: &mut Snapshot) -> io::Result<()> {
    if let Some(root) = locations::read_config_root()? {
        business_db::capture((data, config), &root, snapshot)?;
    }
    Ok(())
}

fn issue(snapshot: &mut Snapshot, (kind, key): Domain, message: String) {
    snapshot.issues.push((kind.into(), key.into(), message));
}

// 保留原始读错给报告；共享观察者另用 contended 标记把这次差异暂缓。
fn failure(snapshot: &mut Snapshot, scope: Domain, error: io::Error) {
    if scope != resources::ROOT_SCOPE && error.kind() == io::ErrorKind::WouldBlock {
        snapshot.contended.insert((scope.0.into(), scope.1.into()));
    }
    let reason = crate::UiIssue::from_io(&error).and_then(crate::UiIssue::volume_reason);
    issue(snapshot, scope, reason.map_or_else(|| error.to_string(), str::to_owned));
}

fn collect(snapshot: &mut Snapshot, scope: Domain, run: impl FnOnce(&mut Snapshot) -> io::Result<()>) {
    if let Err(error) = run(snapshot) {
        failure(snapshot, scope, error);
    }
}

fn collect_browser(snapshot: &mut Snapshot, (data, config): (&Path, &Path), available: bool) {
    if available {
        collect(snapshot, BROWSER, |s| browser::capture(data, config, s));
        return;
    }
    // 原页面失联时保留浏览器的可信键；无读数不能作为一份空档案提交。
    snapshot.deferred.insert((BROWSER.0.into(), BROWSER.1.into()));
    issue(snapshot, BROWSER, "原 Chromium 页面不可访问，请稍后复查".into());
}

pub(in crate::server::metadata) fn capture_with_browser(available: bool) -> io::Result<Snapshot> {
    capture_between(available, || Ok(()))
}

pub(in crate::server::metadata) fn capture_between(
    available: bool,
    mut checkpoint: impl FnMut() -> io::Result<()>,
) -> io::Result<Snapshot> {
    let mut snapshot = Snapshot::default();
    let path = fixed::path()?;
    let default = path.parent().ok_or_else(|| invalid("固定目录异常"))?;
    // 活动索引损坏时仍可从固定库展示位置候选；不能把默认根当成已确认的现场。
    collect(&mut snapshot, LAYOUT, |s| layout::capture(default, &default.join("config"), s));
    let Some((data, config)) = observed_roots(&mut snapshot) else { return Ok(snapshot) };
    for (scope, reader) in NATIVE {
        checkpoint()?;
        collect(&mut snapshot, scope, |s| reader(&data, &config, s));
    }
    checkpoint()?;
    collect_browser(&mut snapshot, (&data, &config), available);
    Ok(finalize_observation(snapshot))
}

fn observed_roots(snapshot: &mut Snapshot) -> Option<(PathBuf, PathBuf)> {
    // 不打开替代盘上的 SQLite 或 Chromium，连只读探测也可能留下伴随文件。
    let roots = locations::check_observed_roots().and_then(|()| roots());
    match roots {
        Ok(roots) => Some(roots),
        Err(error) => {
            invalidate_replaced_volume(snapshot, &error);
            failure(snapshot, LAYOUT, error);
            None
        }
    }
}

fn invalidate_replaced_volume(snapshot: &mut Snapshot, error: &io::Error) {
    // 坏位置索引仍可凭原件见证恢复；替代卷则不能获得任何覆盖方向。
    if crate::UiIssue::from_io(error).is_some_and(|e| matches!(e.code, "STORAGE_VOLUME_CHANGED" | "STORAGE_VOLUME_UNAVAILABLE")) {
        *snapshot = Snapshot::default();
    }
}

fn finalize_observation(snapshot: Snapshot) -> Snapshot {
    // 域间检查点允许布局变化；末次核对失败时不能保留任何已采集的现场值。
    let Err(error) = locations::check_observed_roots() else { return snapshot };
    drop(snapshot);
    let mut failed = Snapshot::default();
    failure(&mut failed, LAYOUT, error);
    failed
}

/// 一条域级读错同时阻止子项被当作删除。布局失败也会阻止绑定到该布局的各域。
pub(in crate::server::metadata) fn covers((scope, member): (&str, &str), (kind, key): (&str, &str)) -> bool {
    if scope == kind {
        return file_member((scope, member), key);
    }
    match (scope, member) {
        // 数据库读错只在结构级扩散；某个个人键损坏不影响其他稳定键。
        ("database", "schema") => business_db::is_kind(kind) || kind == super::super::game_files::KIND,
        ("browser", "*") => browser::is_kind(kind),
        _ => covers_root_domain(scope, kind),
    }
}

fn covers_root_domain(scope: &str, kind: &str) -> bool {
    match scope {
        "layout" => true,
        "config" => configuration::is_kind(kind),
        "resource" => resources::is_kind(kind),
        _ => false,
    }
}

fn file_member((kind, member): (&str, &str), key: &str) -> bool {
    let prefix = (kind == super::super::game_files::KIND).then(|| member.strip_suffix("/*")).flatten();
    match prefix {
        Some(root) => key.strip_prefix(root).is_some_and(|tail| tail.starts_with('/')),
        None => member == "*" || member == key,
    }
}

// 已核实的独立故障优先于资源等待；正常资源争用仍阻止以空读数结算回执。
pub(in crate::server::metadata) fn blocked(snapshot: &Snapshot, kind: &str, key: &str) -> Option<String> {
    let mut pending = None;
    snapshot
        .issues
        .iter()
        .filter(|(scope, member, _)| covers((scope, member), (kind, key)))
        .find_map(|(_, _, reason)| {
            if reason == resources::BUSY_REASON {
                pending = Some(reason);
                None
            } else {
                Some(reason)
            }
        })
        .or(pending)
        .cloned()
}

// 只有锁采集器指定的范围可以推迟资源计划；普通读错不冒充写者持锁。
pub(in crate::server::metadata) fn resource_busy(snapshot: &Snapshot, (kind, key): (&str, &str)) -> bool {
    (kind == resources::ROOT_SCOPE.0 || resources::is_kind(kind))
        && snapshot.issues.iter().any(|(scope, member, reason)| reason == resources::BUSY_REASON && covers((scope, member), (kind, key)))
}
