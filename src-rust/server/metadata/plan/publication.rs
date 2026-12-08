//! 每个目标按原域规则写入，随后从业务层回读。跨卷不承诺统一回滚。
use super::*;
use crate::server::filesystem::UserDirs;
use std::ffi::OsStr;

/// 路径来自重新核对的本机布局，不从恢复载荷中取绝对写入目标。
pub(super) struct Targets {
    pub data: PathBuf,
    config: PathBuf,
}
impl Targets {
    pub fn locate(store: &Store, batch: &[Step], report: &Report) -> io::Result<Self> {
        // 活动位置索引本身受损时，布局项目必须仍能在固定 HOME 中独立发布。
        // 混合的批次即使有布局候选也不能借固定根绕过卷核对。
        if batch.iter().all(|s| s.item.kind == "layout") {
            let fixed = fixed::path()?;
            let data = fixed.parent().ok_or_else(|| invalid("固定目录无父级"))?.to_owned();
            return Ok(Self { config: data.join("config"), data });
        }
        // 其他项目只可发布到选择时的卷，不能先迁移再用旧计划修复新根。
        Source::check_layout(&store.db, report)?;
        crate::server::filesystem::locations::check_observed_roots()?;
        let (data, config) = roots()?;
        Ok(Self { data, config })
    }
    fn config_root(&self) -> io::Result<File> {
        let dirs = UserDirs::current()?;
        if self.config != dirs.config_dir() {
            return Err(stale());
        }
        dirs.open_config_root()
    }

    // 已有替换日志时，活动库的暂时缺失不能跳过其余域的复核。
    pub fn resume_database(&self, store: &Store, batch: &[Step], (report, id): (&Report, &str)) -> io::Result<(Report, (u64, u64))> {
        // 替换被打断时主库可能已经搬走；先核对不依赖它的所有对象，再由原日志验证半成品。
        let others = batch.iter().filter(|s| !business_db::is_kind(&s.item.kind));
        for step in others {
            step.validate(report, Some(&self.data))?;
        }
        // 先补齐登记要求的原始字节，再让暂存数据库成为活动库。
        let replacement = business_db::resume_with(&self.config_root()?, id, |parent, name| {
            check_receipts(&store.db, batch.iter().map(Step::receipt), true)?;
            groups::verify_receipts(store, batch.iter().filter(|s| s.before.receipt_group.is_some()).map(|s| s.receipt().0))?;
            self.resume_evidence(batch)?;
            self.verify_candidate((parent, name), batch)
        })?;
        Ok((inspect(store)?, replacement))
    }
    fn resume_evidence(&self, batch: &[Step]) -> io::Result<()> {
        let installs = batch.iter().filter(|s| !s.accept && installs::is_kind(&s.item.kind));
        for step in installs {
            installs::preflight(&self.data, &step.item)?;
            installs::publish_evidence(&self.data, &step.item)?;
        }
        Ok(())
    }
    /// 在任何源开始发布前核对整批，并判断是否需要为数据库打开写事务。
    pub fn preflight(&self, batch: &[Step], (report, resume): (&Report, bool), replacement: Option<(u64, u64)>) -> io::Result<bool> {
        for step in batch {
            self.check_preflight_source(step, (report, resume), replacement)?;
        }
        // 回执归组先于目标容量计算，避免把未被授权的批次报成可发布。
        check_observed_receipts(report, batch)?;
        let mut checks = WriteChecks::default();
        for step in batch {
            self.preflight_step(step, (report, replacement), &mut checks)?;
        }
        if checks.database {
            // 库内步骤共用同一个配置根，只核对一次写权限。
            retain_blocker(&mut checks.blocker, ReadOnly::Config.check(&self.config_root()?))?;
        }
        checks.blocker.map_or(Ok(checks.database), Err)
    }

    fn check_preflight_source(&self, step: &Step, (report, resume): (&Report, bool), replacement: Option<(u64, u64)>) -> io::Result<()> {
        if replacement.is_some() && business_db::is_kind(&step.item.kind) {
            return step.require_readback(report, replacement);
        }
        step.validate(report, resume.then_some(self.data.as_path()))
    }

    fn preflight_step(
        &self,
        step: &Step,
        (report, replacement): (&Report, Option<(u64, u64)>),
        checks: &mut WriteChecks,
    ) -> io::Result<()> {
        if step.before.config_stage.is_some() {
            return Ok(()); // 已持久化的配置暂存与保全原件在 validate 内独立核对。
        }
        // 接受当前数据只改变元数据指针；仅核对关联原件，不安排写入。
        if step.accept {
            return self.verify_import(step);
        }
        if step.done {
            return Ok(());
        }
        if business_db::is_kind(&step.item.kind) {
            return self.preflight_database(step, (report, replacement), checks);
        }
        if step.before.resource_stage.is_none() && step.reached(report) {
            return Ok(());
        }
        self.preflight_file(step, checks)
    }

    fn preflight_database(
        &self,
        step: &Step,
        (report, replacement): (&Report, Option<(u64, u64)>),
        checks: &mut WriteChecks,
    ) -> io::Result<()> {
        // 已提交的同一业务库或已核验替换都不需要第二个写事务。
        if replacement.is_some() || step.database_committed(report) {
            return Ok(());
        }
        checks.database = true;
        if installs::is_kind(&step.item.kind) {
            retain_blocker(&mut checks.blocker, installs::preflight_write(&self.data, &step.item))?;
        }
        Ok(())
    }

    // 配置暂存和本轮其他候选共享预算，但分别执行原业务域的预检。
    fn preflight_file(&self, step: &Step, checks: &mut WriteChecks) -> io::Result<()> {
        // 根身份错误直接停止；只有目标检查明确报告的只读原因可留到批末。
        let checked = if step.before.full_backup().is_some() || configuration::is_kind(&step.item.kind) {
            let root = self.config_root()?;
            match step.before.full_backup() {
                Some(binding) => binding.preflight_write(&root, &mut checks.budget),
                None => configuration::preflight_write(&root, (&step.item, step.before.witness.as_deref()), &mut checks.budget),
            }
        } else {
            self.preflight_external(step, &mut checks.budget)
        };
        retain_blocker(&mut checks.blocker, checked)
    }

    fn preflight_external(&self, step: &Step, budget: &mut StageBudget) -> io::Result<()> {
        // 已暂存的资源不再计入容量，但仍要核对它的原件与目标。
        if let Some(ticket) = &step.before.resource_stage {
            return resources::preflight_bound(&self.data, &step.item, ticket);
        }
        if resources::is_kind(&step.item.kind) {
            return resources::preflight_write(&self.data, &step.item, budget);
        }
        preflight_write(&self.data, &self.config, &step.item)
    }

    pub fn database(
        &self,
        store: &mut Store,
        batch: &[Step],
        (needed, resume, rebuild, commit): (bool, bool, Option<&str>, Option<&str>),
    ) -> io::Result<Option<(u64, u64)>> {
        let staged = if needed { self.stage_database(store, batch, (resume, rebuild, commit))? } else { None };
        // 即使不需要业务库暂存，其他域的写入也须先标记 publishing。
        let Some((mut stage, items)) = staged else {
            record_stage(store, None)?;
            return Ok(None);
        };
        record_stage(store, Some(&mut stage))?;
        // 在数据库登记生效前，安装的收据及匹配原件必须已经持久化。
        for item in items.iter().filter(|i| installs::is_kind(&i.kind)) {
            installs::publish_evidence(&self.data, item)?;
        }
        stage.publish(|parent, name| {
            check_receipts(&store.db, batch.iter().map(Step::receipt), true)?;
            self.verify_candidate((parent, name), batch)
        })
    }

    fn stage_database<'a>(
        &self,
        store: &Store,
        batch: &'a [Step],
        (resume, rebuild, commit): (bool, Option<&str>, Option<&str>),
    ) -> io::Result<Option<(business_db::Staged, Vec<&'a Item>)>> {
        let root = self.config_root()?;
        business_db::stage((&self.data, &self.config, &root), (rebuild.is_some(), commit), |mut snapshot| {
            // 限定在库内依赖，不能在业务写事务中反向获取浏览器或资源锁。
            check_receipts(&store.db, batch.iter().map(Step::receipt), rebuild.is_some() || snapshot.database_file.is_none())?;
            verify_database_steps(store, batch)?;
            layout::capture(&self.data, &self.config, &mut snapshot)?;
            let fresh = scan::build_database(store, snapshot)?;
            check_rebuild(&fresh, batch, rebuild)?;
            let items = selected_database(batch, &fresh, resume.then_some(self.data.as_path()))?;
            Ok((items, fresh.snapshot))
        })
    }

    fn verify_candidate(&self, (parent, name): (&File, &OsStr), batch: &[Step]) -> io::Result<()> {
        // 只在需要替换数据库时从暂存库回读业务字段和安装证据。
        let snapshot = business_db::candidate((&self.data, &self.config_root()?), parent, name)?;
        let rows: std::collections::BTreeMap<_, _> = snapshot.items.iter().map(|i| ((&i.kind, &i.key), &i.value)).collect();
        for step in batch.iter().filter(|s| business_db::is_kind(&s.item.kind)) {
            self.verify_import(step)?;
            let actual = rows.get(&(&step.item.kind, &step.item.key)).copied();
            (scan::blocked(&snapshot, &step.item.kind, &step.item.key).is_none() && step.matches_value(actual))
                .then_some(())
                .ok_or_else(|| invalid(format!("{} / {} 暂存回读不匹配，未切换数据库", step.item.kind, step.item.key)))?;
        }
        Ok(())
    }
    fn verify_import(&self, step: &Step) -> io::Result<()> {
        // 用户接纳和暂存回读都需要原目录仍在线；空目标不是一份可验证的声明。
        if step.item.kind == directory_imports::KIND && step.target.is_some() {
            directory_imports::preflight(&self.data, &step.item)?;
        }
        Ok(())
    }
    fn full_backup(&self, store: &mut Store, step: &mut Step) -> io::Result<()> {
        let root = self.config_root()?;
        root.lock()?;
        let authorize = |db: &Connection, step: &Step| {
            step.check_head(db)?;
            Source::check_stored_backup_layout(db)
        };
        if step.before.config_stage.is_none() {
            // 写入前再次核对可信头：配置锁不保护索引前态。
            authorize(&store.db, step)?;
            ReadOnly::Config.check(&root)?;
            step.before.config_stage = Some(step.before.full_backup().ok_or_else(stale)?.stage(&root)?);
            let tx = store.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
            authorize(&tx, step)?;
            remember_source(&tx, &step.id, &step.before)?;
            save(&tx, "publishing", true)?;
            let committed = tx.commit();
            committed.map_err(sql)?;
        }
        let binding = step.before.full_backup().ok_or_else(stale)?;
        let ticket = step.before.config_stage.as_ref().ok_or_else(stale)?;
        binding.publish(&root, (&step.item, ticket), || authorize(&store.db, step))
    }

    fn file(&self, store: &mut Store, step: &mut Step) -> io::Result<()> {
        // 早先步骤可能触及同一卷，覆写前重新取得报告和对应见证。
        let report = inspect(store)?;
        step.check_head(&store.db)?;
        step.check_previous(store)?;
        step.validate(&report, Some(&self.data))?;
        if step.before.full_backup().is_some() {
            return self.full_backup(store, step);
        }
        if let Some(ticket) = &step.before.config_stage {
            // 已记录阶段的步骤只能按旧凭据续作，不能重新保全原件。
            return configuration::resume(&self.config_root()?, &step.item, ticket);
        }
        if step.reached(&report) {
            return Ok(());
        }
        // 浏览器值没有可移动的单个文件，覆盖前保留经过白名单校验的逻辑原件。
        if browser::is_kind(&step.item.kind)
            && let Some(old) = step.actual(&report)
        {
            preserve_browser(store, old)?;
        }
        if configuration::is_kind(&step.item.kind) {
            let before = &mut step.before;
            let item = &step.item;
            let witness = before.witness.clone();
            let historical = before.previous_witness().map(str::to_owned);
            let selected = (item, (witness.as_deref(), historical.as_deref()));
            return configuration::restore(&self.config_root()?, selected, |ticket| {
                before.previous_value(&store.db, &store.objects, (&item.kind, &item.key))?;
                before.config_stage = Some(ticket.clone());
                remember_source(&store.db, &step.id, before)
            });
        }
        restore((&self.data, &self.config), &step.item, step.before.witness.as_deref())
    }
    pub fn finish_step(&self, store: &mut Store, step: &mut Step, replacement: Option<(u64, u64)>) -> io::Result<()> {
        // done 只省去重复发布；整批结束前仍将独立复查它的后态。
        let in_database = business_db::is_kind(&step.item.kind);
        if step.done && !in_database {
            return Ok(());
        }
        if !step.done && !step.accept && !in_database {
            self.publish_external(store, step)?;
        }
        // 即使业务层已经发布，还要用独立回读核对前态再记完成。
        let readback = inspect(store)?;
        step.check_previous(store)?;
        step.check_head(&store.db)?;
        self.check_file_publication(step)?;
        step.require_readback(&readback, replacement)?;
        if step.done {
            return Ok(());
        }
        // 进度只代表此步回读完成，不能代表可信头已切换或其他卷也成功。
        let marked = store.db.execute("UPDATE steps SET done=1 WHERE id=?", [&step.id]).map_err(sql)?;
        if marked != 1 {
            return Err(stale());
        }
        step.done = true;
        Ok(())
    }

    fn check_file_publication(&self, step: &Step) -> io::Result<()> {
        // 整文件发布由其绑定核对；普通配置只允许使用本步骤的凭据。
        if step.before.full_backup().is_some() {
            return Ok(());
        }
        let Some(ticket) = &step.before.config_stage else { return Ok(()) };
        ticket.published(&self.config_root()?, &step.item)?.then_some(()).ok_or_else(stale)
    }

    fn publish_external(&self, store: &mut Store, step: &mut Step) -> io::Result<()> {
        if !resources::is_kind(&step.item.kind) {
            return self.file(store, step);
        }
        let report = inspect(store)?;
        step.check_head(&store.db)?;
        step.validate(&report, Some(&self.data))?;
        let dirs = UserDirs::current()?;
        if dirs.data_dir() != self.data {
            return Err(stale());
        }
        let previous = step.before.resource_stage.clone();
        resources::restore(&dirs.open_data_dir()?, (&step.item, previous.as_ref()), |ticket| {
            step.before.resource_stage = Some(ticket.clone());
            remember_source(&store.db, &step.id, &step.before)
        })
    }
}

// 容量跨步累积；只读诊断延迟处理，源变化等错误仍立即中止。
#[derive(Default)]
struct WriteChecks {
    database: bool,
    blocker: Option<io::Error>,
    budget: StageBudget,
}

fn verify_database_steps(store: &Store, batch: &[Step]) -> io::Result<()> {
    for step in batch.iter().filter(|s| business_db::is_kind(&s.item.kind)) {
        step.check_head(&store.db)?;
        step.check_previous(store)?;
    }
    Ok(())
}

// 阶段凭据只更新尚未完成的同一步，不能重新签发已结算或被替换的步骤。
fn remember_source(db: &Connection, id: &str, source: &Source) -> io::Result<()> {
    let changed = db.execute("UPDATE steps SET source=? WHERE id=? AND done=0", params![source.to_json()?, id]).map_err(sql)?;
    (changed == 1).then_some(()).ok_or_else(stale)
}

// 继续纯读取预检；旧见证等错误不能被只读原因掩盖，精确配置角色优先于通用目标。
fn retain_blocker(blocker: &mut Option<io::Error>, check: io::Result<()>) -> io::Result<()> {
    if let Err(error) = check {
        let Some(reason) = ReadOnly::from_io(&error) else { return Err(error) };
        if blocker.is_none()
            || matches!(blocker.as_ref().and_then(ReadOnly::from_io), Some(ReadOnly::Target)) && !matches!(reason, ReadOnly::Target)
        {
            *blocker = Some(error);
        }
    }
    Ok(())
}

fn selected_database<'a>(batch: &'a [Step], report: &Report, resuming: Option<&Path>) -> io::Result<Vec<&'a Item>> {
    let mut items = Vec::new();
    for step in batch.iter().filter(|step| business_db::is_kind(&step.item.kind)) {
        // 不能把抢在写锁之前提交的第三态当成新的已确认前态。
        step.validate(report, resuming)?;
        if !step.accept && !step.database_committed(report) {
            items.push(&step.item);
        }
    }
    // C: 启动器关联引用已核验的安装收据；调用者的选择顺序不能颠倒发布依赖。
    items.sort_by_key(|i| i.kind == directory_imports::KIND);
    Ok(items)
}

// 数据卷与索引不在同一事务里。先持久化清单标识，才能在下一次接手时知道该续作哪一份。
fn record_stage(store: &mut Store, stage: Option<&mut business_db::Staged>) -> io::Result<()> {
    let tx = store.db.transaction().map_err(sql)?;
    if let Some(stage) = stage {
        save(&tx, "databaseStage", stage.id())?;
    }
    save(&tx, "publishing", true)?;
    let committed = tx.commit();
    committed.map_err(sql)
}
fn preserve_browser(store: &mut Store, item: &Item) -> io::Result<()> {
    store.with_objects(|s| {
        let tx = s.db.transaction().map_err(sql)?;
        let digest = objects::store_document(&tx, &s.objects, &item.value)?;
        let saved = tx.execute("INSERT OR IGNORE INTO originals VALUES(?,?,?)", params![item.kind, item.key, digest]);
        saved.map_err(sql)?;
        let committed = tx.commit();
        committed.map_err(sql)
    })
}

#[cfg(test)]
mod tests;
