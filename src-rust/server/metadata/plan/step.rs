//! 断点续作只承认登记的前态、已校验的后态，或业务域证明的中间态。
use super::*;
use configuration::full_backup;

mod source;
mod verification;

pub(super) use source::Source;
pub(in crate::server::metadata) use source::unbound_source;

/// 执行状态单独存放，不能仅凭目标文件存在就推断已成功发布。
pub(super) struct Step {
    pub id: String,
    pub item: Item,
    pub accept: bool,
    /// 受管步骤的前态在整批完成前保留，不被阶段性回读替换。
    pub before: Source,
    pub target: Option<String>,
    pub done: bool,
}
impl Step {
    fn from_row(store: &Store, row: &rusqlite::Row) -> io::Result<Self> {
        // 先按索引列原顺序解码身份；目标对象要等授权类型一致才打开。
        let target: Option<String> = row.get(5).map_err(sql)?;
        let kind: String = row.get(1).map_err(sql)?;
        let key: String = row.get(2).map_err(sql)?;
        let action: String = row.get(3).map_err(sql)?;
        let id: String = row.get(0).map_err(sql)?;
        let accept = action == "accept";
        let encoded: String = row.get(4).map_err(sql)?;
        let before = Source::from_json(&encoded)?;
        let selected = Identity { kind: &kind, key: &key, id: &id, action: &action };
        let portable_id = selected.check_config(&before, target.as_deref())?;
        // keep 是接受的一种，不允许被加载成可写业务步骤。
        selected.check_database(&before, accept)?;
        if before.keep && !accept {
            return Err(stale());
        }
        let value = if let Some(previous) = &before.previous {
            selected.check_previous(&target, previous)?;
            before.previous_value(&store.db, &store.objects, (&kind, &key))?.ok_or_else(stale)?
        } else {
            // 没有目标对象代表已确认删除，不是未读出的空值。
            match &target {
                Some(d) => objects::document(store, d)?,
                None => serde_json::json!({"formatVersion":1,"deleted":true}),
            }
        };
        let done = row.get(6).map_err(sql)?;
        let item = Item { kind, key, value };
        let step = Self { id, item, accept, before, target, done };
        step.check_authorization(store, portable_id)?;
        step.check_head(&store.db)?;
        Ok(step)
    }

    fn check_authorization(&self, store: &Store, portable_id: bool) -> io::Result<()> {
        let before = &self.before;
        let item = &self.item;
        // 资源归档凭据只属于资源写入步骤，配置与接受不能借其跳过预检。
        if before.resource_stage.is_some() && (self.accept || !resources::is_kind(&item.kind) || before.config_stage.is_some()) {
            return Err(stale());
        }
        if portable_id {
            // 同一投影必须同时通过本机布局与可移植索引身份授权。
            portable_settings::from_projection(&item.value)?;
            portable::authorize(&store.db, &store.objects, before)?;
        }
        if before.previous.is_some() {
            let validate =
                if item.kind == personal::PROFILE { personal::validate_previous_profile } else { configuration::validate_previous };
            validate(item).map_err(|_| stale())?;
        }
        Ok(())
    }

    // 保留序号的原顺序，退休项不参与分批授权或最终结算。
    pub fn load(store: &Store) -> io::Result<Vec<Self>> {
        const LOAD: &str = "SELECT id,kind,key,action,source,target,done FROM steps ORDER BY ordinal";
        let mut stmt = store.db.prepare(LOAD).map_err(sql)?;
        let mut rows = stmt.query([]).map_err(sql)?;
        let mut batch = Vec::new();
        while let Some(row) = rows.next().map_err(sql)? {
            if is_retired_kind(row.get_ref(1).map_err(sql)?.as_str().map_err(io::Error::other)?) {
                continue;
            }
            batch.push(Self::from_row(store, row)?);
        }
        if batch.len() != 1 && batch.iter().any(|step| step.before.explicit_config()) {
            return Err(stale());
        }
        Ok(batch)
    }
    pub fn receipt(&self) -> ((&str, &str), Option<&str>) {
        // 计划覆盖的是完整业务凭据组，不按目标对象把成员去重。
        ((&self.item.kind, &self.item.key), self.before.receipt_group.as_deref())
    }
    pub fn database_bound(&self) -> bool {
        self.before.database_bound(self.accept)
    }
    pub fn database_committed(&self, report: &Report) -> bool {
        // 私有凭据随原库事务提交；内容恰好相同不构成此证明。
        self.before.commit_token().is_some_and(|token| report.snapshot.database_commit.as_deref() == Some(token))
    }
    pub fn check_head(&self, db: &Connection) -> io::Result<()> {
        let key = (self.item.kind.as_str(), self.item.key.as_str());
        let trusted = self.before.database.is_none() && self.id == scan::id(key.0, key.1, "trusted");
        self.before.check_head(db, key, trusted)
    }
    pub fn check_previous(&self, store: &Store) -> io::Result<()> {
        // 续作独立重验外部包授权或恢复上一代所绑定的坏头。
        if self.before.portable.is_some() {
            return portable::authorize(&store.db, &store.objects, &self.before);
        }
        self.before.previous_value(&store.db, &store.objects, (&self.item.kind, &self.item.key)).map(drop)
    }

    /// 从活动投影取原值；备份候选不等于待替换的现场原件。
    pub fn actual<'a>(&self, r: &'a Report) -> Option<&'a Item> {
        r.snapshot.items.iter().find(|i| i.kind == self.item.kind && i.key == self.item.key)
    }
    /// 对同一业务键，备份行的候选摘要不能代表正式可信头。
    pub fn trusted<'a>(&self, report: &'a Report) -> Option<&'a Row> {
        report.rows.iter().find(|r| r.kind == self.item.kind && r.key == self.item.key && r.source == "trusted")
    }
}

/// 索引行里的动作和宿主生成的身份必须与载荷中的授权类型一致。
struct Identity<'a> {
    kind: &'a str,
    key: &'a str,
    id: &'a str,
    action: &'a str,
}

impl Identity<'_> {
    fn check_config(&self, before: &Source, target: Option<&str>) -> io::Result<bool> {
        let global = (self.kind, self.key) == (configuration::HOME, configuration::HOME_KEY);
        self.check_full_backup(before, target, global)?;
        let portable_id = global && self.id == scan::id(self.kind, self.key, portable::SOURCE);
        if before.portable.is_some() != portable_id || portable_id && (self.action != "restore" || target.is_none()) {
            return Err(stale());
        }
        Ok(portable_id)
    }

    fn check_full_backup(&self, before: &Source, target: Option<&str>, global: bool) -> io::Result<()> {
        let whole_id = global && self.id == scan::id(self.kind, self.key, full_backup::SOURCE);
        let valid = match &before.full_backup {
            Some(backup) => whole_id && self.action == "restore" && target == backup.target.as_deref(),
            None => !whole_id,
        };
        valid.then_some(()).ok_or_else(stale)
    }

    fn check_database(&self, before: &Source, accept: bool) -> io::Result<()> {
        let Some(database) = &before.database else { return Ok(()) };
        let requires_token = database.file.is_some() && !accept;
        let source_matches = business_db::is_kind(self.kind) && before.config_stage.is_none();
        let valid_receipt = before.receipt_group.is_none() || before.receipt_database == database.file;
        if !source_matches || database.commit.is_some() != requires_token || !valid_receipt {
            return Err(stale());
        }
        // 没有已绑定的库文件就不能携带其创建时间。
        if database.file.is_none() && database.birth.is_some() {
            return Err(stale());
        }
        Ok(())
    }

    fn check_previous(&self, target: &Option<String>, previous: &source::Previous) -> io::Result<()> {
        // 历史授权只能执行带原报告 ID 的同一恢复时点。
        let valid =
            self.action == "restore" && self.id == scan::id(self.kind, self.key, "previous") && target.as_ref() == Some(&previous.target);
        valid.then_some(()).ok_or_else(stale)
    }
}
