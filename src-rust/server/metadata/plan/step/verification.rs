//! 每次执行和结算都重新匹配确认前态、可核验后态或业务域签发的中间态。
use super::*;
use crate::server::filesystem::UserDirs;

impl Step {
    fn require_observed(&self, report: &Report, replacement: Option<(u64, u64)>, readback: bool) -> io::Result<()> {
        // 先匹配源身份与历史，再核对配置发布凭据；最后检查资源争用。
        if business_db::is_kind(&self.item.kind) && (self.database_bound() || replacement.is_some()) {
            self.check_database_identity(report, replacement)?;
        }
        if let Some(previous) = &self.before.previous {
            self.check_previous_source(report, previous)?;
        }
        if configuration::is_kind(&self.item.kind) {
            self.check_config_source(report, readback)?;
        }
        if scan::resource_busy(&report.snapshot, (&self.item.kind, &self.item.key)) {
            return Err(resources::busy_error());
        }
        Ok(())
    }

    fn check_database_identity(&self, report: &Report, replacement: Option<(u64, u64)>) -> io::Result<()> {
        let expected = replacement.or_else(|| self.before.database_file());
        if report.snapshot.database_file != expected {
            return Err(stale());
        }
        // 已记录替换日志时按新 inode 核对；其他步骤不能越过旧 inode 的重用。
        if replacement.is_some() {
            return Ok(());
        }
        let birth_changed = self.before.database.as_ref().is_some_and(|db| report.snapshot.database_birth != db.birth);
        if birth_changed || self.accept && !self.original_in(report) {
            return Err(stale());
        }
        Ok(())
    }

    fn original_in(&self, report: &Report) -> bool {
        report.rows.iter().any(|r| r.id == self.id && self.before.matches(r))
    }

    fn check_previous_source(&self, report: &Report, previous: &source::Previous) -> io::Result<()> {
        let current = self.trusted(report).filter(|row| self.matches_damaged_head(row)).ok_or_else(stale)?;
        // 发布凭据可证明原件已移动；可信坏头仍必须维持同一摘要与代次。
        if self.before.config_stage.is_some() || self.database_committed(report) {
            return Ok(());
        }
        let previous_offered = self.before.matches(current) && report.rows.iter().any(|row| self.matches_previous(row, previous));
        previous_offered.then_some(()).ok_or_else(stale)
    }

    fn matches_damaged_head(&self, row: &Row) -> bool {
        row.damaged && row.trusted == self.before.head && row.generation == self.before.generation
    }

    fn matches_previous(&self, row: &Row, previous: &source::Previous) -> bool {
        row.id == self.id
            && row.source == "previous"
            && row.actions.contains(&"restore")
            && row.trusted.as_ref() == Some(&previous.target)
            && row.witness.as_ref() == Some(&previous.witness)
            && row.latest_fault.as_ref() == Some(&previous.fault)
    }

    fn check_config_source(&self, report: &Report, readback: bool) -> io::Result<()> {
        if !self.before.config_bound() || self.accept && !self.original_in(report) {
            return Err(stale());
        }
        let requires_stage = readback && self.before.explicit_config();
        let Some(ticket) = &self.before.config_stage else {
            return (!requires_stage).then_some(()).ok_or_else(stale);
        };
        let root = UserDirs::current()?.open_config_root()?;
        let published = match self.before.full_backup() {
            Some(binding) => binding.published(&root, &self.item, ticket)?,
            None => ticket.published(&root, &self.item)?,
        };
        // 即使调用方不要求回读，一旦标记完成也必须有发布证据。
        if self.accept || !published && (self.done || requires_stage) {
            return Err(stale());
        }
        Ok(())
    }

    pub fn require_readback(&self, report: &Report, replacement: Option<(u64, u64)>) -> io::Result<()> {
        // 单步与最终结算共用实读，不以早先的 done 标记替代现场。
        self.require_observed(report, replacement, true)?;
        if business_db::is_kind(&self.item.kind) && !self.accept && replacement.is_none() && !self.database_committed(report) {
            return Err(stale());
        }
        if self.restores_resources() {
            // 资源读数需要原件保全凭据，不能只看新内容是否存在。
            self.verify_resource_stage()?;
        }
        if !self.reached(report) {
            return Err(invalid(format!("{} 项发布后未通过回读", self.item.kind)));
        }
        Ok(())
    }

    fn restores_resources(&self) -> bool {
        !self.accept && resources::is_kind(&self.item.kind)
    }

    // 外部归档复核不重写文件，第三态须返回给计划执行器。
    fn verify_resource_stage(&self) -> io::Result<()> {
        let ticket = self.before.resource_stage.as_ref().ok_or_else(stale)?;
        let data = UserDirs::current()?.data_dir();
        resources::check_bound(&data, &self.item, ticket)?.then_some(()).ok_or_else(stale)
    }

    pub fn reached(&self, report: &Report) -> bool {
        if self.restores_resources() && self.before.resource_stage.is_none() {
            return false;
        }
        self.target_is_observable(report) && self.matches_value(self.actual(report).map(|item| &item.value))
    }

    fn target_is_observable(&self, report: &Report) -> bool {
        if self.before.explicit_config() {
            return self.before.config_stage.is_some() && self.source_readable(report);
        }
        if self.before.keep {
            return self.keep_observed(report);
        }
        if self.before.previous.is_some() {
            // 坏可信头依然显示不可用；后态只能由可读的活动源证明。
            return self.source_readable(report);
        }
        !self.trusted(report).is_some_and(|row| self.readback_blocked(report, row))
    }

    fn keep_observed(&self, report: &Report) -> bool {
        self.accept
            && self.before.receipt_group.is_some()
            && self.trusted(report).is_some_and(|row| Source::keep_value(row) && self.before.matches(row) && self.target == row.trusted)
    }

    fn source_readable(&self, report: &Report) -> bool {
        scan::blocked(&report.snapshot, &self.item.kind, &self.item.key).is_none()
    }

    fn readback_blocked(&self, report: &Report, row: &Row) -> bool {
        // 独立 .bak 的后态来自活动业务文件，不依赖被替换的坏可信头。
        if row.damaged && self.id != row.id && self.target.is_some() {
            return scan::blocked(&report.snapshot, &row.kind, &row.key).is_some();
        }
        matches!(row.state.as_str(), "unavailable" | "runtime-pending" | "corrupted")
    }

    // 秘密不会进入恢复对象，业务投影相同即可；不可读永远不等于删除。
    pub fn matches_value(&self, actual: Option<&Value>) -> bool {
        let target = self.target.as_ref().map(|_| &self.item.value);
        let actual = installs::observed_value((&self.item.kind, &self.item.key), actual, target);
        scan::equivalent_for((&self.item.kind, &self.item.key), (actual, target))
    }
    fn intermediate(&self, data: &Path, current: Option<&Row>) -> io::Result<bool> {
        if self.done {
            return Ok(false);
        }
        // 只有业务域持有的原始发布日志能证明一个尚未到后态的部分写入。
        if !installs::is_kind(&self.item.kind) {
            return Ok(false);
        }
        let recorded = self.before.witness.as_deref().and_then(database_part);
        let observed = current.and_then(|r| r.witness.as_deref()).and_then(database_part);
        // 原件可部分发布，但原始数据库那一半必须仍是所选见证；缺见证不授权重新登记。
        if recorded.is_none() || recorded != observed {
            return Ok(false);
        }
        installs::resumable(data, &self.item)
    }

    pub fn validate(&self, report: &Report, resuming: Option<&Path>) -> io::Result<()> {
        // 首次应用与恢复都执行代次检查，不能因上一次完成写入而跳过。
        let trusted = self.trusted(report);
        if !self.same_generation(trusted) {
            return Err(stale());
        }
        self.require_observed(report, None, false)?;
        if self.before.keep {
            // 保持不进入中间态；它只能承认还在同一回执组的前态。
            return self.reached(report).then_some(()).ok_or_else(stale);
        }
        if let Some(binding) = self.before.portable().filter(|_| self.before.config_stage.is_none()) {
            // 还未暂存时核对外部包绑定的本机原件，不能按普通配置候选续作。
            let root = UserDirs::current()?.open_config_root()?;
            let current = configuration::previous_witness(&root, &self.item, self.before.witness.as_deref())?;
            return (!self.done && current == binding.original).then_some(()).ok_or_else(stale);
        }
        self.validate_target(report, trusted, resuming)
    }

    fn same_generation(&self, trusted: Option<&Row>) -> bool {
        // 可信代次和回执组都属于确认边界，不能单独替换其一。
        trusted.map_or(0, |r| r.generation) == self.before.generation
            && trusted.and_then(|r| r.receipt_group.as_deref()) == self.before.receipt_group.as_deref()
    }

    fn validate_target(&self, report: &Report, trusted: Option<&Row>, resuming: Option<&Path>) -> io::Result<()> {
        // 使用确认 ID 定位候选，与已核对的可信行分开。
        let row = report.rows.iter().find(|r| r.id == self.id);
        if self.restores_resources() {
            return self.validate_resources(row, resuming);
        }
        if let Some(backup) = self.before.full_backup().filter(|_| self.before.config_stage.is_none()) {
            return self.validate_backup((trusted, row), backup);
        }
        if business_db::is_kind(&self.item.kind) {
            return self.validate_database(report, row, resuming);
        }
        self.validate_file(report, row, resuming)
    }

    fn validate_resources(&self, row: Option<&Row>, resuming: Option<&Path>) -> io::Result<()> {
        if let Some(ticket) = &self.before.resource_stage {
            let data = resuming.ok_or_else(stale)?;
            let archived = resources::check_bound(data, &self.item, ticket)?;
            return (!self.done || archived).then_some(()).ok_or_else(stale);
        }
        // 无凭据的旧待办只能从原确认前态开始，不能按碰巧相同的业务值补签。
        if self.done || !row.is_some_and(|r| self.before.matches(r)) {
            return Err(stale());
        }
        if let Some(data) = resuming {
            resources::require_idle(data, &self.item)?;
        }
        Ok(())
    }

    fn validate_backup(&self, (trusted, row): (Option<&Row>, Option<&Row>), binding: &full_backup::Binding) -> io::Result<()> {
        // 整文件备份同时核对当前可信行及备份自身的动作和原件见证。
        let proof = binding.witness()?;
        let candidate =
            |row: &Row| row.actions.contains(&"restore") && row.trusted == self.target && row.witness.as_deref() == Some(proof.as_str());
        (!self.done && trusted.is_some_and(|r| self.before.matches(r)) && row.is_some_and(candidate)).then_some(()).ok_or_else(stale)
    }

    fn validate_database(&self, report: &Report, row: Option<&Row>, resuming: Option<&Path>) -> io::Result<()> {
        if self.database_committed(report) {
            return (resuming.is_some() && self.reached(report)).then_some(()).ok_or_else(stale);
        }
        // 没有同一 SQLite 事务的私有凭据，即使投影等于目标也不能直接结算。
        let original = || self.before.previous.is_some() || row.is_some_and(|r| self.before.matches(r));
        if (self.accept || !self.done) && original() {
            return Ok(());
        }
        self.resume_database(row, resuming)
    }

    fn resume_database(&self, row: Option<&Row>, resuming: Option<&Path>) -> io::Result<()> {
        // 接受步骤没有写入阶段，不能借其他步骤的发布日志越过前态。
        let data = resuming.filter(|_| !self.accept).ok_or_else(stale)?;
        self.intermediate(data, row)?.then_some(()).ok_or_else(stale)
    }

    fn validate_file(&self, report: &Report, row: Option<&Row>, resuming: Option<&Path>) -> io::Result<()> {
        if self.before.config_stage.is_some() {
            return (resuming.is_some() && configuration::is_kind(&self.item.kind)).then_some(()).ok_or_else(stale);
        }
        // 没有发布清单时只承认用户最初选择的现场。
        let original = row.is_some_and(|r| self.before.matches(r));
        if self.before.previous.is_some() || !self.done && original {
            return Ok(());
        }
        // 后态字节碰巧相同不能代替配置发布凭据，也不能补发旧确认。
        if configuration::is_kind(&self.item.kind) {
            return (self.accept && original).then_some(()).ok_or_else(stale);
        }
        // 首次应用遇到第三态立即停止。只有已发布的计划才允许续作。
        let data = resuming.ok_or_else(stale)?;
        (self.reached(report) || self.intermediate(data, row)?).then_some(()).ok_or_else(stale)
    }
}

fn database_part(witness: &str) -> Option<&str> {
    witness.split_once(':').map(|(db, _)| db)
}
