//! 按源域采集只读快照。业务锁争用和其他读错分开记录，是否推迟由持有布局租约的调用方决定。
use super::super::{Snapshot, browser, business_db, configuration, fixed, history, invalid, layout, resources, roots};
use std::{io, path::Path};

type Domain = (&'static str, &'static str);
type Reader = fn(&Path, &Path, &mut Snapshot) -> io::Result<()>;
// 每个读取器的失败限定在自己的域，不能让本次宿主检查退化成一份空快照。
const NATIVE: [(Domain, Reader); 3] =
    [(("database", "schema"), business_db::capture), (("config", "*"), configuration::capture), (("resource", "*"), resources::capture)];
const LAYOUT: Domain = ("layout", "active");
const BROWSER: Domain = ("browser", "*");

fn issue(snapshot: &mut Snapshot, (kind, key): Domain, message: String) {
    snapshot.issues.push((kind.into(), key.into(), message));
}

// 保留原始读错给报告；共享观察者另用 contended 标记把这次差异暂缓。
fn failure(snapshot: &mut Snapshot, scope: Domain, error: io::Error) {
    if error.kind() == io::ErrorKind::WouldBlock {
        snapshot.contended.insert((scope.0.into(), scope.1.into()));
    }
    issue(snapshot, scope, error.to_string());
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
    let mut snapshot = Snapshot::default();
    let path = fixed::path()?;
    let default = path.parent().ok_or_else(|| invalid("固定目录异常"))?;
    // 活动索引损坏时仍可从固定库展示位置候选；不能把默认根当成已确认的现场。
    collect(&mut snapshot, LAYOUT, |s| layout::capture(default, &default.join("config"), s));
    let (data, config) = match roots() {
        Ok(roots) => roots,
        Err(error) => {
            failure(&mut snapshot, LAYOUT, error);
            return Ok(snapshot);
        }
    };
    for (scope, reader) in NATIVE {
        collect(&mut snapshot, scope, |s| reader(&data, &config, s));
    }
    collect_browser(&mut snapshot, (&data, &config), available);
    Ok(snapshot)
}

/// 一条域级读错同时阻止子项被当作删除。布局失败也会阻止绑定到该布局的各域。
pub(in crate::server::metadata) fn covers((scope, member): (&str, &str), (kind, key): (&str, &str)) -> bool {
    if scope == kind {
        return member == key || member == "*";
    }
    match (scope, member) {
        // 数据库读错只在结构级扩散；某个个人键损坏不影响其他稳定键。
        ("database", "schema") => business_db::is_kind(kind) || history::is_kind(kind),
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

// 同一键卷身份错误和内容差异同时出现时，采用先记录的源级诊断。
pub(in crate::server::metadata) fn blocked(snapshot: &Snapshot, kind: &str, key: &str) -> Option<String> {
    snapshot.issues.iter().find_map(|(scope, member, reason)| covers((scope, member), (kind, key)).then(|| reason.clone()))
}
