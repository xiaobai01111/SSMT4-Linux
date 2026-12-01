//! “接受”要求现场可完整校验；“还原”还要证明写入目标仍是原来的卷或安装。
use super::{
    scan::{self, Row},
    *,
};

pub(super) struct Context<'a> {
    pub snapshot: &'a Snapshot,
    pub layout_changed: bool,
    pub database_missing: bool,
}

// 只有适配器明确支持删除的对象，才可把可信世代的空指针用作还原目标。
pub(super) fn allows_tombstone(kind: &str) -> bool {
    configuration::is_kind(kind)
        || matches!(kind, "proton_imports" | "game_launch_profiles" | "migoto_importer_options")
        || browser::supports_deletion(kind)
}

impl Context<'_> {
    pub(super) fn reason(&self, (k, key): (&str, &str), has_current: bool) -> Option<String> {
        // 位置未重验之前，不能用默认根的数据向原选择确认覆盖。
        if k != "layout" && self.layout_changed {
            return Some("活动存储位置已改变，请先核对位置".into());
        }
        // 严重损坏但迁移历史可核实的库只投影经过验证的个人行；错误行仍不可接受。
        if has_current && self.database_missing && personal::is_kind(k) {
            return self.snapshot.issues.iter().find_map(|(scope, member, reason)| {
                (*scope == "layout" || (scope == k && (member == key || *member == "*"))).then(|| reason.clone())
            });
        }
        scan::blocked(self.snapshot, k, key)
    }

    // 接受当前并不等于为现有安装重新授予归属；仍须核对原发布证据。
    fn may_accept(&self, row: &Row, current: Option<&Item>, old: Option<&Value>) -> bool {
        if row.reason.is_some() {
            return false;
        }
        match current {
            Some(item) if installs::is_kind(&row.kind) => installs::safe_accept(old, item),
            Some(_) => true,
            None => self.confirmed_absence(&row.kind),
        }
    }

    fn confirmed_absence(&self, kind: &str) -> bool {
        if matches!(kind, "database" | "layout" | "browser") {
            return false;
        }
        // 缺失主库不能作为逐项删除的证据；有可读现场的键不受这条删除规则影响。
        !self.database_missing || !(business_db::is_kind(kind) || history::is_kind(kind))
    }

    // 历史只能浏览。重放这些行会触发活动库的任务结算与可见性更新。
    fn restorable_source(&self, r: &Row) -> bool {
        if history::is_kind(&r.kind) {
            return false;
        }
        let tombstone = r.generation > 0 && allows_tombstone(&r.kind);
        if r.trusted.is_none() && !tombstone {
            return false;
        }
        if r.reason.is_none() {
            return true;
        }
        // 见证可能来自原文件或完整主库/日志组；有读错而无见证时不能授权覆盖。
        r.witness.is_some() && (!self.layout_changed || r.kind == "layout")
    }

    // 候选校验失败保留原有「接受」权限，但不显示「还原」。
    pub(super) fn set(&self, r: &mut Row, current: Option<&Item>, old: Option<Value>) {
        if matches!(r.state.as_str(), "consistent" | "runtime-pending") || r.kind == "credential" {
            return;
        }
        if self.rebuild_only(&r.kind) || !valid_binding(r, current, old.as_ref()) {
            return;
        }
        if self.may_accept(r, current, old.as_ref()) {
            r.actions.push("accept");
        }
        if self.restorable_source(r) {
            offer_restore(r, old);
        }
    }
    fn rebuild_only(&self, kind: &str) -> bool {
        // 已退役的格式只能通过整库预览确认；不能抽一行绕过未结任务核对。
        business_db::is_kind(kind) && matches!(self.snapshot.rebuild, Some(rebuild::Origin::Known | rebuild::Origin::Blocked(_)))
    }
}

fn offer_restore(r: &mut Row, old: Option<Value>) {
    let value = old.unwrap_or_else(|| serde_json::json!({"formatVersion":1,"deleted":true}));
    let item = Item { kind: r.kind.clone(), key: r.key.clone(), value };
    match validate_target(&item) {
        Ok(()) => r.actions.insert(0, "restore"),
        Err(e) => r.reason = Some(e.to_string()),
    }
}

fn valid_binding(row: &mut Row, current: Option<&Item>, old: Option<&Value>) -> bool {
    let Some(item) = current.filter(|_| row.kind == directory_imports::KIND) else { return true };
    if old.is_some_and(|saved| saved != &item.value) {
        row.reason = Some("已有不同的外部目录绑定，不能覆盖；请先核对登记".into());
        return false;
    }
    if let Err(error) = validate_target(item) {
        // 离线的旧导入仍能浏览或解绑；未验证的绑定不能成为新的恢复点。
        row.state = "unavailable".into();
        row.reason = Some(error.to_string());
        return false;
    }
    true
}
/// 这里只决定能否向用户提供候选。真正写入前还须在独占租约下按报告再次验证。
pub(super) fn validate_target(item: &Item) -> io::Result<()> {
    if item.kind == "layout" {
        let path = fixed::path()?;
        return layout::preflight(&path, &path, item);
    }
    if item.kind == directory_imports::KIND {
        let (data, _) = roots()?;
        return directory_imports::preflight(&data, item);
    }
    if installs::is_kind(&item.kind) {
        let (d, _) = roots()?;
        return installs::preflight(&d, item);
    }
    if configuration::is_kind(&item.kind) || resources::is_kind(&item.kind) {
        let (d, c) = roots()?;
        return preflight(&d, &c, item);
    }
    Ok(())
}

/// 先判读错再判内容差异，防止源不可读时把双边的空值判成一致。
pub(super) fn state(unavailable: bool, now: Option<&Value>, old: Option<&Value>) -> &'static str {
    if unavailable {
        return "unavailable";
    }
    if scan::equivalent(now, old) {
        return "consistent";
    }
    match (now, old) {
        (None, _) => "missing",
        (_, None) => "added",
        _ => "changed",
    }
}
