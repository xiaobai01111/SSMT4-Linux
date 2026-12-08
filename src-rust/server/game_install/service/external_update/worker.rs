//! 检查冻结差异；发布时只读取这一代的目标和预像，不查询最新资源。

use super::{Action, Pending, Service, Work, Worklist, progress::Stage, stale, store, unsupported};
use crate::{
    logging::business,
    server::{
        database::{self, Database},
        download::{DownloadManager, object_identity},
        game_install::{
            external_update::{self, Delta, Media},
            imports, layout,
            manifest::{self, Install, Plan},
        },
        task_cache,
    },
};
use rusqlite::Connection;
use std::{fs::File, io, path::Path, thread, time::Duration};

// 一个共享工人持有业务连接；网络和哈希不占队列锁。
struct Runner<'a> {
    service: &'a Service,
    manager: &'a DownloadManager,
    stopping: &'a dyn Fn() -> bool,
}

impl Service {
    pub(crate) fn run_external_updates(&self, manager: &DownloadManager, stopping: &dyn Fn() -> bool) -> io::Result<()> {
        let mut db = database::for_user()?;
        self.queue_update_retirement(&mut *self.lock()?);
        let runner = Runner { service: self, manager, stopping };
        while let Some(work) = runner.next(&db)? {
            match work {
                Pending::Update(work) => runner.run_work(&mut db, &work)?,
                Pending::Repair(work) => work.run((self, &mut db), (manager, stopping))?,
            }
            // 终态提交后才释放工作锁和回收缓存，不能把收据先于最后一次验证展示。
            self.queue_update_retirement(&mut *self.lock()?);
        }
        Ok(())
    }
}

impl Runner<'_> {
    fn next(&self, db: &Database) -> io::Result<Option<Pending>> {
        let mut state = self.service.lock()?;
        // 上个工人已结算并释放游戏锁；空闲或新令牌不能继承此前的磁盘读数。
        state.external_updates.live = None;
        state.external_updates.live_repair = None;
        loop {
            // 关闭仍消费已应答的意图，按失败或中断结算；停止检查后却不派发新写入。
            if let Some(work) = state.external_updates.take_pending() {
                return Ok(Some(work));
            }
            if state.closed {
                return Ok(None);
            }
            if std::mem::take(&mut state.external_updates.cleanup) {
                drop(state);
                self.clean_cache(db)?;
                state = self.service.lock()?;
                continue;
            }
            // 绑定更正和工人派发共用唤醒条件，不靠界面轮询启动任务。
            state = self.service.wake.wait(state).map_err(|_| stale())?;
        }
    }

    fn run_work(&self, db: &mut Database, work: &Work) -> io::Result<()> {
        let (from, failed, error) = match &work.action {
            Action::Check(quality) => {
                // 成功的检查已提交差异页或零差异回执，只有失败才需要独立写终态。
                let Err(error) = self.check((db, work), quality) else { return Ok(()) };
                ("checking", "failed", Some(error))
            }
            Action::Apply => {
                let result = self.apply(db.read_connection().map_err(io::Error::other)?, work);
                ("applying", "interrupted", result.err())
            }
        };
        let text = error.as_ref().map(|cause| diagnostic(work, cause));
        let to = text.as_ref().map_or("complete", |_| failed);
        self.settle((db.read_connection().map_err(io::Error::other)?, work), ((from, to), text.as_deref()))
    }

    fn check(&self, (db, work): (&mut Database, &Work), quality: &str) -> io::Result<()> {
        self.running()?;
        // 渠道来自绑定；拿到修订后冻结同一发布项，不允许资源热更新替换这一轮输入。
        let revision = self.service.install_source(&work.game)?.revision;
        let plan = manifest::freeze(&work.game, (&work.binding.channel, quality), &revision)?;
        work.validate_plan(&plan)?;
        let mut progress = self.service.file_samples(&work.token, Stage::Scanning);
        let mut delta = external_update::scan(&work.binding.update_root()?, &plan, &mut progress)?;
        // 固定百条页的最大编码量必须低于套接字上限，不能留下无法查看的确认令牌。
        if delta.changes.iter().any(|change| change.path.len() >= 4096) {
            return Err(io::Error::other("目标文件路径过长，无法展示外部更新计划"));
        }
        self.running()?;
        // 外盘在长时间散列中仍可被移走；不展示已经脱离当前登记的检查结果。
        work.binding.update_root()?;
        // 全部一致时只提交目标摘要；不分配缓存编号、不序列化可能很大的 Sophon 计划。
        let conn = db.read_connection().map_err(io::Error::other)?;
        let cache = freeze((&self.service.root, conn), &plan, &mut delta)?;
        store::checked(db, (&work.token, &plan), (&delta, cache.as_ref()))
    }

    fn apply(&self, conn: &Connection, work: &Work) -> io::Result<()> {
        self.running()?;
        // 缓存只向宿主提供冻结原料；断网、变化或重开后的错误都保留原令牌。
        let (cache, delta, retry) = store::load(conn, &work.token)?;
        let media = open_media(&self.service.root, &cache)?;
        work.validate_plan(media.plan())?;
        self.publish((conn, work), (&media, &delta, retry))
    }

    fn publish(&self, (db, work): (&Connection, &Work), (media, delta, retry): (&Media, &Delta, bool)) -> io::Result<()> {
        let binding = &work.binding;
        binding.update_root()?;
        let mut network = self.service.samples(&work.token, Stage::Downloading);
        let staged = media.stage((self.manager, self.stopping), delta, &mut |done, total| network((done, total), "", None))?;
        let root = binding.update_root()?;
        // 未开始发布时，全部差异必须仍和用户所见一致；已有恢复槽时只能重放原计划。
        let mut recheck = self.service.file_samples(&work.token, Stage::Rechecking);
        if !retry && external_update::scan(&root, media.plan(), &mut recheck)? != *delta {
            return Err(io::Error::other("外部游戏文件已变化，请重新检查更新"));
        }
        let total = delta.changes.len() as u64;
        let mut writing = self.service.samples(&work.token, Stage::Writing);
        for (index, change) in delta.changes.iter().enumerate() {
            self.running()?;
            writing((index as u64, total), &change.path, None);
            let file = staged.open(change)?;
            // 下载和重组可能耗时；每个目标都要从当前登记再次确认原盘身份。
            let root = binding.update_root()?;
            if index == 0 && !retry {
                // 先持久标记再允许首次外部写入；没有回执时不能把半成品视作旧版。
                store::mark_publishing(db, &work.token)?;
            }
            external_update::publish((&root, &work.token), media.plan(), (change, &file))?;
            writing((index as u64 + 1, total), &change.path, None);
        }
        work.verify_output(media.plan(), self.service)
    }

    fn clean_cache(&self, db: &Database) -> io::Result<()> {
        let conn = db.read_connection().map_err(io::Error::other)?;
        // 暂时无法清理不该停掉工人；未知缓存仍不会自动取得删除权。
        if let Err(error) = retire(&self.service.root, conn, self.manager) {
            business::recovery("game_directory_update", None, &error.to_string());
        }
        Ok(())
    }

    fn running(&self) -> io::Result<()> {
        if (self.stopping)() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "下载宿主正在关闭，请手动重试外部游戏更新"));
        }
        Ok(())
    }

    fn settle(&self, (db, work): (&Connection, &Work), (edge, error): ((&str, &str), Option<&str>)) -> io::Result<()> {
        // SQLite 暂时争锁时只重试写回执，不再次运行产生该结果的更新。
        while let Err(cause) = store::settle(db, (&work.token, edge), error) {
            if (self.stopping)() || cause.kind() == io::ErrorKind::InvalidInput {
                return Err(cause);
            }
            business::recovery("game_directory_update", Some(work.binding.job_id), &cause.to_string());
            thread::sleep(Duration::from_secs(1));
        }
        Ok(())
    }
}

impl Worklist {
    fn take_pending(&mut self) -> Option<Pending> {
        let work = self.pending.pop_front()?;
        if let Pending::Repair(repair) = &work {
            // 取消请求在同一队列锁下看到工人领取后的令牌，不会落进移交空档。
            self.live_repair = Some(repair.cancellation());
        }
        Some(work)
    }
}

impl Work {
    fn validate_plan(&self, plan: &Plan) -> io::Result<()> {
        // 不运行安装向导，也不把某个新版程序自动改为已绑定游戏的启动入口。
        if plan.prefix_launcher.is_some()
            || plan.required_launcher.is_some()
            || !matches!(plan.install, Install::Files {} | Install::Blocks { .. } | Install::PatcherPak { .. })
        {
            return Err(unsupported());
        }
        let binding = &self.binding;
        // 用户更正的入口仍属于导入登记，发布只管目标文件，不重写启动设置。
        if plan.game_id != self.game || plan.folder != binding.folder || plan.channel != binding.channel {
            return Err(stale());
        }
        Ok(())
    }

    fn verify_output(&self, plan: &Plan, service: &Service) -> io::Result<()> {
        // 先完整验证目标，再回收本次发布的恢复槽。
        let mut progress = service.file_samples(&self.token, Stage::Verifying);
        external_update::verify(&self.binding.update_root()?, plan, &mut progress)?;
        external_update::finish((&self.binding.update_root()?, &self.token))?;
        // 末次核对当前挂载，不能只因为之前固定的旧根通过验证就登记完成。
        self.binding.update_root().map(|_| ())
    }
}

pub(super) fn freeze((root, db): (&Path, &Connection), plan: &Plan, delta: &mut Delta) -> io::Result<Option<store::Cache>> {
    // 全部一致时不分配缓存编号，也不序列化可能很大的 Sophon 计划。
    if delta.changes.is_empty() {
        return Ok(None);
    }
    // 独立缓存身份不借用导入任务号；普通清理不拥有此更新的专用过程记录。
    let id = layout::allocate(root, db)?;
    let (_, dir) = task_cache::open_task(root, id)?;
    let directory = object_identity(&dir)?;
    let sha256 = plan.save(&dir)?;
    let first = (!delta.assets.is_empty()).then(|| task_cache::reserve_range(root, delta.assets.len(), db)).transpose()?;
    Media::freeze(root, (id, &dir), (&sha256, &delta.assets, first))?;
    Ok(Some(store::Cache { id, directory, sha256, assets: std::mem::take(&mut delta.assets) }))
}

pub(super) fn open_media(root: &Path, cache: &store::Cache) -> io::Result<Media> {
    let (_, dir): (_, File) = task_cache::open_task(root, cache.id)?;
    if object_identity(&dir)? != cache.directory {
        return Err(io::Error::other("更新缓存目录已变化，未操作替代目录"));
    }
    Media::load(root, (cache.id, &dir), &cache.sha256)
}

fn retire(root: &Path, db: &Connection, manager: &DownloadManager) -> io::Result<()> {
    for token in store::retirement(db)? {
        let result = store::payload(db, &token).and_then(|(cache, bytes, _, _)| {
            open_media(root, &cache)?.retire(manager, (&cache.assets, bytes))?;
            store::retired(db, &token)
        });
        // 缓存结算失败不会撤回已验证的新版本，也不在未知替换目录中寻找文件。
        if let Err(error) = result {
            business::recovery("game_directory_update", None, &error.to_string());
        }
    }
    store::prune(db)
}

fn diagnostic(work: &Work, error: &io::Error) -> String {
    let text = error.to_string();
    business::phase("game_directory_update", (work.binding.job_id, Some(&work.game)), ("error", "interrupted", Some(&text)));
    if let Some(issue) = crate::UiIssue::from_io(error)
        && imports::update_issue(issue.code).is_some()
    {
        return issue.code.into();
    }
    text[..text.floor_char_boundary(2048)].to_owned()
}
