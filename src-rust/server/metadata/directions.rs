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
        // 固定索引可以独立恢复；仍须逐一核验可信版本指定的原目录。
        if (k, key) == ("layout", "active") && self.snapshot.layout_absent {
            return None;
        }
        // 位置未重验之前，不能用默认根的数据向原选择确认覆盖。
        if k != "layout" && self.layout_changed {
            return Some("活动存储位置已改变，请先核对位置".into());
        }
        // 严重损坏但迁移历史可核实的库只投影经过验证的个人行；错误行仍不可接受。
        if has_current && self.database_missing && personal::is_kind(k) {
            return self.personal_issue((k, key));
        }
        scan::blocked(self.snapshot, k, key)
    }

    fn personal_issue(&self, (kind, key): (&str, &str)) -> Option<String> {
        self.snapshot.issues.iter().find_map(|(scope, member, reason)| {
            (*scope == "layout" || (scope == kind && (member == key || *member == "*"))).then(|| reason.clone())
        })
    }

    // 接受当前并不等于为现有安装重新授予归属；仍须核对原发布证据。
    fn may_accept(&self, row: &Row, current: Option<&Item>, old: Option<&Value>) -> bool {
        if row.reason.is_some() {
            return false;
        }
        match current {
            Some(item) if installs::is_kind(&row.kind) => installs::safe_accept(old, item),
            Some(_) => true,
            // 登记消失不能证明用户卸载；只有卸载事务的回执能结算删除。
            None if installs::is_kind(&row.kind) => false,
            None => self.confirmed_absence(&row.kind),
        }
    }

    fn confirmed_absence(&self, kind: &str) -> bool {
        // 游戏文件的删除可能由更新或运行时生成；同名文件消失不授予删除其备份的权限。
        if matches!(kind, "database" | "layout" | "browser" | game_files::KIND) {
            return false;
        }
        // 缺失主库不能作为逐项删除的证据；有可读现场的键不受这条删除规则影响。
        !self.database_missing || !business_db::is_kind(kind)
    }

    fn restorable_source(&self, r: &Row) -> bool {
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
        let consistent = r.state == "consistent";
        let conflict = r.receipt_state == Some(groups::CONFLICT);
        if r.damaged || matches!(r.state.as_str(), "excluded" | "runtime-pending") || (consistent && !conflict) {
            return;
        }
        if self.rebuild_only(&r.kind) || !valid_binding(r, current, old.as_ref()) {
            return;
        }
        if consistent {
            self.offer_keep(r, current);
            return;
        }
        let selectable = r.receipt_group.is_none() || conflict;
        if selectable && self.may_accept(r, current, old.as_ref()) {
            r.actions.push("accept");
        }
        if self.restorable_source(r) {
            // 即使暂不提供方向，仍保留物理校验失败的原因供报告和计划复查。
            offer_restore(r, old, selectable);
        }
    }

    fn offer_keep(&self, row: &mut Row, current: Option<&Item>) {
        // 保持不会写业务源，也不会把实测内容登记成新世代。
        if row.reason.is_none() && (current.is_some() || self.confirmed_absence(&row.kind)) {
            row.actions.push("keep");
        }
    }

    fn rebuild_only(&self, kind: &str) -> bool {
        // 不允许逐项计划在库结构缺失/不可用时隐式切换主库；健康结构仍支持普通行恢复。
        business_db::is_kind(kind)
            && (self.database_missing
                || matches!(
                    self.snapshot.rebuild,
                    Some(rebuild::Origin::Known | rebuild::Origin::Unreadable | rebuild::Origin::Readable | rebuild::Origin::Blocked(_))
                ))
    }
}

fn offer_restore(r: &mut Row, old: Option<Value>, selectable: bool) {
    let value = old.unwrap_or_else(|| serde_json::json!({"formatVersion":1,"deleted":true}));
    let item = Item { kind: r.kind.clone(), key: r.key.clone(), value };
    match validate_target(&item) {
        Ok(()) if selectable => r.actions.insert(0, "restore"),
        Ok(()) => (),
        Err(e) => r.reason = Some(reason_text(&e)),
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
        row.reason = Some(reason_text(&error));
        return false;
    }
    true
}

pub(super) fn reason_text(error: &io::Error) -> String {
    directory_imports::reason_key(error).map_or_else(|| error.to_string(), str::to_owned)
}

/// 这里只决定能否向用户提供候选。真正写入前还须在独占租约下按报告再次验证。
pub(super) fn validate_target(item: &Item) -> io::Result<()> {
    let kind = item.kind.as_str();
    match kind {
        "layout" => {
            let path = fixed::path()?;
            layout::preflight(&path, &path, item)
        }
        directory_imports::KIND => directory_imports::preflight(&roots()?.0, item),
        kind if installs::is_kind(kind) => installs::preflight(&roots()?.0, item),
        kind if configuration::is_kind(kind) => configuration::preflight(&roots()?.1, item),
        kind if resources::is_kind(kind) || kind == game_files::KIND => validate_linked_files(item),
        _ => Ok(()),
    }
}

fn validate_linked_files(item: &Item) -> io::Result<()> {
    // 两类文件的现场都可能横跨数据卷和配置卷，须核对同一次解析的活动根。
    let (data, config) = roots()?;
    if item.kind == game_files::KIND {
        return game_files::preflight((&data, &config), item);
    }
    resources::preflight(&data, &config, item)
}

/// 先判读错再判内容差异，防止源不可读时把双边的空值判成一致。
pub(super) fn state(key: (&str, &str), unavailable: bool, (now, old): (Option<&Value>, Option<&Value>)) -> &'static str {
    if unavailable {
        return "unavailable";
    }
    if scan::equivalent_for(key, (now, old)) {
        return "consistent";
    }
    match (now, old) {
        (None, _) => "missing",
        (_, None) => "added",
        _ => "changed",
    }
}
