//! 每个目标按原域规则写入，随后从业务层回读。跨卷不承诺统一回滚。
use super::*;

/// 路径来自重新核对的本机布局，不从恢复载荷中取绝对写入目标。
pub(super) struct Targets {
    pub data: PathBuf,
    config: PathBuf,
}
impl Targets {
    pub fn locate(store: &Store, batch: &[Step], report: &Report) -> io::Result<Self> {
        // 活动位置索引本身受损时，布局项目必须仍能在固定 HOME 中独立发布。
        if batch.iter().all(|s| s.item.kind == "layout") {
            let fixed = fixed::path()?;
            let data = fixed.parent().ok_or_else(|| invalid("固定目录无父级"))?.to_owned();
            return Ok(Self { config: data.join("config"), data });
        }
        // 其他项目只可发布到选择时的卷，不能先迁移再用旧计划修复新根。
        let selected = state::<Source>(&store.db, "planLayout")?;
        if selected != Source::layout(report) {
            return Err(stale());
        }
        let (data, config) = roots()?;
        Ok(Self { data, config })
    }
    pub fn resume_database(&self, store: &Store, batch: &[Step], report: &Report) -> io::Result<Option<Report>> {
        let Some(id) = state::<Option<String>>(&store.db, "databaseStage")?.flatten() else {
            return Ok(None);
        };
        // 替换被打断时主库可能已经搬走；先核对不依赖它的所有对象，再由原日志验证半成品。
        let others = batch.iter().filter(|s| !business_db::is_kind(&s.item.kind));
        for step in others {
            step.validate(report, Some(&self.data))?;
        }
        // 先补齐登记要求的原始字节，再让暂存数据库成为活动库。
        business_db::resume_with(&self.config, &id, || self.resume_evidence(batch))?;
        inspect(store).map(Some)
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
    pub fn preflight(&self, batch: &[Step], (report, resume): (&Report, bool)) -> io::Result<bool> {
        let mut database = false;
        for step in batch {
            step.validate(report, resume.then_some(self.data.as_path()))?;
            // 接受当前数据只改变元数据指针；这里不能对业务源触发写操作。
            if step.accept || step.reached(report) {
                continue;
            }
            if business_db::is_kind(&step.item.kind) {
                database = true;
            } else {
                preflight(&self.data, &self.config, &step.item)?;
            }
        }
        Ok(database)
    }
    pub fn database(&self, store: &mut Store, batch: &[Step], (needed, resume): (bool, bool)) -> io::Result<()> {
        let staged = if needed {
            business_db::stage(&self.data, &self.config, |mut snapshot| {
                // 只重建库内步骤依赖的源；不在写事务里获取浏览器或资源文件的锁。
                layout::capture(&self.data, &self.config, &mut snapshot)?;
                let fresh = scan::build(store, snapshot)?;
                selected_database(batch, &fresh, resume.then_some(self.data.as_path()))
            })?
        } else {
            None
        };
        let Some((mut stage, items)) = staged else {
            return record_stage(store, None);
        };
        record_stage(store, Some(&mut stage))?;
        // 在数据库登记生效前，安装的收据及匹配原件必须已经持久化。
        for item in items.iter().filter(|i| installs::is_kind(&i.kind)) {
            installs::publish_evidence(&self.data, item)?;
        }
        stage.publish()
    }
    fn file(&self, store: &mut Store, step: &Step) -> io::Result<()> {
        // 早先步骤可能触及同一卷，覆写前重新取得报告和对应见证。
        let report = inspect(store)?;
        step.validate(&report, Some(&self.data))?;
        if step.reached(&report) && !self.unfinished_resources(step)? {
            return Ok(());
        }
        // 浏览器值没有可移动的单个文件，覆盖前保留经过白名单校验的逻辑原件。
        if browser::is_kind(&step.item.kind)
            && let Some(old) = step.actual(&report)
        {
            preserve_browser(store, old)?;
        }
        restore((&self.data, &self.config), &step.item, step.before.witness.as_deref())
    }
    fn unfinished_resources(&self, step: &Step) -> io::Result<bool> {
        if !resources::is_kind(&step.item.kind) {
            return Ok(false);
        }
        // 文件已到后态时业务清单仍可能等候最后的同步和归档，不能直接标完成。
        resources::resumable(&self.data, &step.item)
    }
    pub fn finish_step(&self, store: &mut Store, step: &Step) -> io::Result<()> {
        // done 只省去重复发布；整批结束前仍将独立复查它的后态。
        if step.done {
            return Ok(());
        }
        if !step.accept && !business_db::is_kind(&step.item.kind) {
            self.file(store, step)?;
        }
        if !step.reached(&inspect(store)?) {
            return Err(invalid(format!("{} 项发布后未通过回读", step.item.kind)));
        }
        // 进度只代表此步回读完成，不能代表可信头已切换或其他卷也成功。
        let marked = store.db.execute("UPDATE steps SET done=1 WHERE id=?", [&step.id]).map_err(sql)?;
        if marked != 1 {
            return Err(stale());
        }
        Ok(())
    }
}

fn selected_database<'a>(batch: &'a [Step], report: &Report, resuming: Option<&Path>) -> io::Result<Vec<&'a Item>> {
    let mut items = Vec::new();
    for step in batch.iter().filter(|step| business_db::is_kind(&step.item.kind)) {
        // 不能把抢在写锁之前提交的第三态当成新的已确认前态。
        step.validate(report, resuming)?;
        if !step.accept && !step.reached(report) {
            items.push(&step.item);
        }
    }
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
