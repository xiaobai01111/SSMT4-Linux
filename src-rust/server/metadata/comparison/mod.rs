//! 一行对应一个有归属的业务键。读取失败和经过核实的缺失不能使用同一个动作集合。
mod inventory;

use super::{
    Item, Snapshot, configuration,
    directions::{self, Context},
    fixed::Store,
    game_archive, groups, installs, objects, package_issue, personal, receipts, resources,
    scan::{self, Row, changed_fields, equivalent, id, roles},
};
use crate::server::filesystem::UserDirs;
use configuration::full_backup;
use inventory::{Inventory, Versions};
use serde_json::Value;
use std::{collections::BTreeMap, io};

// 按类型和稳定键配对，不能只用可能在不同业务域复用的键。
type Key = (String, String);

// 有可信布局时才比较活动位置；首次升级没有可信头，仍按原目录采集。
fn layout_changed(store: &Store, rows: &Inventory) -> io::Result<bool> {
    let key = ("layout".into(), "active".into());
    let trusted = rows.get(&key).filter(|v| v.generation != 0);
    let Some(v) = trusted else {
        return Ok(false);
    };
    let digest = receipts::fingerprint(v.actual.map(|i| &i.value))?;
    Ok(digest != v.digest || v.saved(store).is_err())
}

// 只有已读取的值或确认缺失才构成内容差异；可信副本的配置要求不受普通读错影响。
fn visible_fields(
    kind: &str,
    (old, current): (Option<&Value>, Option<&Value>),
    (deferred, unreadable): (bool, bool),
) -> (Vec<String>, Vec<String>) {
    let fields = if !deferred && !unreadable { changed_fields(kind, old, current) } else { Vec::new() };
    let configuration = if deferred { Vec::new() } else { roles(old, current) };
    (fields, configuration)
}

// 每次比较只使用同一份现场快照；选择完成后仍由执行器重新核验。
struct Comparison<'a> {
    context: Context<'a>,
    store: &'a Store,
    schema: Key,
    database_only: bool,
    known_layout: bool,
    healthy_database: bool,
}

impl Comparison<'_> {
    fn row(&self, pair: Key, sides: Versions, receipt: Option<groups::Member>) -> io::Result<(Row, Option<Row>, Option<Row>)> {
        // 备用候选使用原始观测值；可信行可能按安装适配器的规则投影现场。
        let observed = sides.observed();
        let (old, fault) = self.trusted(&sides);
        let damaged = fault.is_some();
        let (kind, key) = (&pair.0, &pair.1);
        let (source_issue, missing_descriptor) = self.source_issue((kind, key), (observed, old.as_ref()));
        let backup_issue = sides.backup.and(source_issue.as_ref()).cloned();
        let deferred = self.deferred(&pair);
        let absent_config = configuration::is_kind(kind) && observed.is_none() && source_issue.is_none() && !deferred;
        let can_offer_previous = damaged && !deferred && source_issue.is_none();
        let game_evidence = if damaged && !deferred && source_issue.is_none() && receipt.is_none() {
            self.game_evidence((kind, key), &sides)
        } else {
            None
        };
        let reason = fault.or(source_issue);
        let current = installs::observed_value((kind, key), observed, old.as_ref());
        let corrupt_config = self.corrupt_config(&pair, deferred);
        let state = self.state((kind, key), (current, old.as_ref()), (reason.as_deref(), deferred && !damaged, corrupt_config && !damaged));
        // 外部描述符缺失或单侧未读到时，不能把不可读字段显示为已删除。
        let unreadable = missing_descriptor || (reason.is_some() && current.is_none());
        let (fields, needs_configuration) = visible_fields(kind, (old.as_ref(), current), (deferred, unreadable));
        let receipt_database = self.receipt_database(kind, receipt.is_some());
        let witness = self.witness(&pair, absent_config);
        // 可见字段是差异名；两个原始摘要和见证只供计划绑定使用。
        let mut row = Row {
            id: id(kind, key, "trusted"),
            state: state.into(),
            generation: sides.generation,
            fields,
            needs_configuration,
            source: "trusted",
            trusted: sides.digest,
            receipt_state: receipt.as_ref().map(|member| member.state),
            receipt_group: receipt.map(|member| member.group),
            receipt_database,
            actual: receipts::fingerprint(observed)?,
            actions: Vec::new(),
            reason,
            witness,
            latest_fault: None,
            game_evidence,
            damaged,
            kind: pair.0,
            key: pair.1,
        };
        // 先确定可信候选的方向；备份不能绕过位置不一致与锁争用。
        if !deferred {
            self.context.set(&mut row, sides.actual, old);
        }
        let candidate = sides.backup.filter(|_| !self.context.layout_changed && !deferred);
        let backup = Self::backup(&row, candidate, (observed, backup_issue, corrupt_config))?;
        let previous = if can_offer_previous { self.previous(&row, observed) } else { None };
        Ok((row, previous, backup))
    }

    fn game_evidence(&self, (kind, key): (&str, &str), sides: &Versions) -> Option<String> {
        // 只有布局、主库与可信头都已确认，维修才可以绑定到原安装。
        if self.database_only || !self.healthy_database || !self.known_layout || self.context.layout_changed || sides.unsupported {
            return None;
        }
        let site = (kind, key, sides.digest.as_deref()?, sides.generation);
        game_archive::checked(self.store, self.context.snapshot, (site, sides.observed()?)).ok()?.binding()
    }

    fn trusted(&self, sides: &Versions) -> (Option<Value>, Option<String>) {
        // 可信对象读取会核对摘要，错误不能降格为没有可信头。
        match sides.saved(self.store) {
            Ok(value) => (value, None),
            Err(error) => (None, Some(format!("可信副本无法校验：{error}"))),
        }
    }

    fn source_issue(&self, (kind, key): (&str, &str), (observed, old): (Option<&Value>, Option<&Value>)) -> (Option<String>, bool) {
        // 现场已有读错时优先保留原诊断，否则补充安装缺描述符的原因。
        let missing = package_issue::descriptor_missing(kind, observed, old);
        let issue = self.context.reason((kind, key), observed.is_some()).or_else(|| missing.map(str::to_owned));
        (issue, missing.is_some())
    }

    fn receipt_database(&self, kind: &str, has_receipt: bool) -> Option<(u64, u64)> {
        // 待结算的库内记录须绑定当前库身份，即使对应业务行暂时不存在。
        self.context.snapshot.database_file.filter(|_| has_receipt && super::business_db::is_kind(kind))
    }

    fn witness(&self, pair: &Key, absent_config: bool) -> Option<String> {
        // 当前库用逐项见证，不可用库才回退到整组主库/日志。
        let found = self.context.snapshot.witnesses.get(pair);
        found.or_else(|| self.database_witness(&pair.0)).cloned().or_else(|| absent_config.then(|| configuration::ABSENT.to_owned()))
    }

    fn corrupt_config(&self, pair: &Key, deferred: bool) -> bool {
        // 只有读到原位置的损坏见证，才可把配置标记为损坏而不是暂不可用。
        if deferred || self.context.layout_changed || !configuration::is_kind(&pair.0) {
            return false;
        }
        let witness = self.context.snapshot.witnesses.get(pair);
        witness.is_some_and(|witness| configuration::corrupted_witness(witness))
    }

    // 资源范围无读数时隐藏内容差异，但不能隐藏已核实的其他故障。
    fn state(
        &self,
        key: (&str, &str),
        (current, old): (Option<&Value>, Option<&Value>),
        (reason, deferred, corrupt_config): (Option<&str>, bool, bool),
    ) -> &'static str {
        if corrupt_config {
            return "corrupted";
        }
        if key.0 == "credential" {
            return "excluded";
        }
        if deferred && (reason == Some(resources::BUSY_REASON) || !scan::resource_busy(self.context.snapshot, key)) {
            return "runtime-pending";
        }
        directions::state(key, reason.is_some(), (current, old))
    }

    // 当域中的写者还持锁时，暂缺不算删除，备份也不能趁此覆盖。
    fn deferred(&self, pair: &Key) -> bool {
        self.context.snapshot.deferred.iter().any(|(a, b)| scan::covers((a, b), (&pair.0, &pair.1)))
    }

    // 仅库内对象继承主库见证，配置文件和外部安装不能靠 SQLite 身份授权。
    fn database_witness(&self, kind: &str) -> Option<&String> {
        if self.context.snapshot.database_file.is_none() && super::business_db::is_kind(kind) {
            return self.context.snapshot.witnesses.get(&self.schema);
        }
        None
    }

    fn previous_eligible(&self, row: &Row, current: Option<&Value>) -> bool {
        if self.context.layout_changed || row.receipt_group.is_some() || row.generation < 2 {
            return false;
        }
        // 个人行回退须仍有该安装登记；配置则不能从仅核对主库的报告启动恢复。
        if configuration::is_kind(&row.kind) {
            return !self.database_only;
        }
        row.kind == personal::PROFILE
            && current.is_some()
            && self.healthy_database
            && self.context.snapshot.profile_registrations.contains(&row.key)
    }

    fn previous(&self, row: &Row, current: Option<&Value>) -> Option<Row> {
        if !self.previous_eligible(row, current) {
            return None;
        }
        // 没有可核验的历史对象时省略候选，当前行保留原可信副本的诊断。
        let latest = row.trusted.as_deref()?;
        let digest = inventory::previous(self.store, (&row.kind, &row.key), (latest, row.generation)).ok().flatten()?;
        // 只接受登记对象实际缺失或原 inode 内的摘要损坏，不把外来格式或无法访问当作损坏。
        let latest_fault = objects::fault_witness(&self.store.db, &self.store.objects, latest).ok()?;
        let value = objects::document(self.store, &digest).ok()?;
        let item = Item { kind: row.kind.clone(), key: row.key.clone(), value };
        let witness = Self::previous_witness(&item, row.witness.as_deref())?;
        Some(Row {
            id: id(&item.kind, &item.key, "previous"),
            kind: item.kind,
            key: item.key,
            generation: row.generation,
            source: "previous",
            receipt_group: None,
            receipt_database: None,
            receipt_state: None,
            // 即使现场值已与历史一致，可信头仍坏，用户必须明确选择才能建立新世代。
            state: if current.is_none() { "missing" } else { "changed" }.into(),
            fields: changed_fields(&row.kind, Some(&item.value), current),
            needs_configuration: roles(Some(&item.value), current),
            actions: vec!["restore"],
            reason: None,
            trusted: Some(digest),
            actual: row.actual.clone(),
            witness: Some(witness),
            latest_fault: Some(latest_fault),
            game_evidence: None,
            damaged: false,
        })
    }

    fn previous_witness(item: &Item, witness: Option<&str>) -> Option<String> {
        // 配置需要重新核对当前文件身份；个人行沿用同一快照中的记录见证。
        if configuration::is_kind(&item.kind) {
            configuration::validate_previous(item).ok()?;
            let root = UserDirs::current().and_then(|dirs| dirs.open_config_root()).ok()?;
            return configuration::previous_witness(&root, item, witness).ok();
        }
        personal::validate_previous_profile(item).ok()?;
        witness.map(str::to_owned)
    }

    fn home_candidate(&self, key: &Key, entry: &Versions) -> bool {
        // 整配置备份仅用于全量检查中的首页；它依赖已核实的活动布局和可解释的可信头。
        (key.0.as_str(), key.1.as_str()) == (configuration::HOME, configuration::HOME_KEY)
            && !self.database_only
            && self.known_layout
            && !self.context.layout_changed
            && !entry.unsupported
            && !self.deferred(key)
    }

    fn home_backup(&self, row: &mut Row, (previous, backup): (Option<&Row>, Option<&Row>)) -> io::Result<Option<Row>> {
        let candidate = self.context.snapshot.full_global_backup.as_ref();
        let full = candidate.map(|candidate| Self::full_backup(row, candidate)).transpose()?;
        // 已有其他可执行恢复方向时，保留原诊断，不建议用户单独保全首页配置。
        if previous.is_none() && backup.is_none_or(|row| row.actions.is_empty()) && full.is_none() {
            mark_home_without_backup(row);
        }
        Ok(full)
    }

    fn collect(&self, entries: Inventory<'_>, mut pending: BTreeMap<Key, groups::Member>) -> io::Result<Vec<Row>> {
        let s = self.context.snapshot;
        // BTreeMap 保证稳定的键顺序；不同来源的候选紧跟其可信行。
        let mut rows = Vec::with_capacity(entries.len() + s.backups.len() + usize::from(s.full_global_backup.is_some()));
        for (key, entry) in entries {
            // 待结算凭证只归属于同键可信行，不能继承到独立恢复候选。
            let receipt = pending.remove(&key);
            let home = receipt.is_none() && self.home_candidate(&key, &entry);
            let (mut row, previous, backup) = self.row(key, entry, receipt)?;
            let full = if home { self.home_backup(&mut row, (previous.as_ref(), backup.as_ref()))? } else { None };
            rows.push(row);
            rows.extend(previous);
            rows.extend(backup);
            rows.extend(full);
        }
        Ok(rows)
    }

    // 完整备份用自己的内容摘要和绑定；不继承当前可信头的损坏标记。
    fn full_backup(row: &Row, candidate: &full_backup::Candidate) -> io::Result<Row> {
        let mut backup = row.clone();
        backup.id = id(&row.kind, &row.key, full_backup::SOURCE);
        backup.source = full_backup::SOURCE;
        backup.state = "corrupted".into();
        backup.fields.clear();
        backup.needs_configuration.clear();
        backup.actions = vec!["restore"];
        backup.trusted = receipts::fingerprint(candidate.projection.as_ref())?;
        backup.witness = Some(candidate.binding.witness()?);
        backup.damaged = false;
        Ok(backup)
    }

    fn backup(
        row: &Row,
        candidate: Option<&Item>,
        (current, source_issue, corrupt_config): (Option<&Value>, Option<String>, bool),
    ) -> io::Result<Option<Row>> {
        let Some(item) = candidate else {
            return Ok(None);
        };
        // 只保留确有差异的候选。原件不可读时还必须有可验证的保全见证。
        if equivalent(current, Some(&item.value)) || (source_issue.is_some() && row.witness.is_none()) {
            return Ok(None);
        }
        let (actions, reason) = Self::backup_direction(row, item, source_issue);
        let state = if corrupt_config {
            "corrupted"
        } else if current.is_none() {
            "missing"
        } else {
            "changed"
        };
        Ok(Some(Row {
            id: id(&row.kind, &row.key, "backup"),
            kind: row.kind.clone(),
            key: row.key.clone(),
            generation: row.generation,
            source: "backup",
            receipt_group: None,
            receipt_database: None,
            receipt_state: None,
            state: state.into(),
            fields: changed_fields(&row.kind, Some(&item.value), current),
            needs_configuration: roles(Some(&item.value), current),
            actions,
            reason,
            // 备份是另一个可信指纹，仍绑定同一现场和同一对象世代。
            trusted: receipts::fingerprint(Some(&item.value))?,
            actual: row.actual.clone(),
            witness: row.witness.clone(),
            latest_fault: None,
            game_evidence: None,
            damaged: false,
        }))
    }

    fn backup_direction(row: &Row, item: &Item, source_issue: Option<String>) -> (Vec<&'static str>, Option<String>) {
        // 有效备份是独立候选，不能把它当作当前头或仅因它存在而阻止启动。
        if row.receipt_group.is_some() {
            return (Vec::new(), source_issue);
        }
        match directions::validate_target(item) {
            Ok(()) => (vec!["restore"], source_issue),
            Err(error) => (Vec::new(), Some(directions::reason_text(&error))),
        }
    }
}

pub(super) fn rows(store: &Store, s: &Snapshot, database_only: bool) -> io::Result<Vec<Row>> {
    let pending = groups::receipt_members(store, s, database_only)?;
    let mut entries = inventory::load(store, s)?;
    // 某些待结算的新增键可能从未落地，仍须为整组提供一行现场核对结果。
    for key in pending.keys() {
        if !entries.contains_key(key) {
            entries.insert(key.clone(), Versions::default());
        }
    }
    let schema = ("database".into(), "schema".into());
    // 真正缺失/损坏的是经过登记的库；全新用户没有可信库代次。
    let active_schema = entries.get(&schema);
    // 只有活动布局已核验且没有待结算变更，整配置文件才有已知的写入目标。
    let layout_key = ("layout".into(), "active".into());
    let known_layout = entries.get(&layout_key).is_some_and(|v| v.generation > 0 && v.actual.is_some())
        && !pending.contains_key(&layout_key)
        && !s.issues.iter().any(|(kind, _, _)| matches!(kind.as_str(), "config" | "layout"));
    let context = Context {
        snapshot: s,
        layout_changed: layout_changed(store, &entries)?,
        database_missing: active_schema.is_some_and(|v| v.generation > 0 && v.actual.is_none()),
    };
    let healthy_database = s.database_file.is_some() && s.rebuild.is_none() && active_schema.is_some_and(|v| v.actual.is_some());
    let compare = Comparison { context, store, schema, database_only, known_layout, healthy_database };
    compare.collect(entries, pending)
}

fn mark_home_without_backup(row: &mut Row) {
    if !row.damaged {
        return;
    }
    // 只对已经核对过的现场建议保全；未知读错或位置问题保留原诊断。
    let Some(witness) = row.witness.as_deref().filter(|w| *w != configuration::ABSENT) else { return };
    let reason = if configuration::corrupted_witness(witness) {
        "dataRecovery.reason.homeConfigInvalidNoCopy"
    } else {
        "dataRecovery.reason.homeConfigReadableNoCopy"
    };
    row.reason = Some(reason.into());
}
