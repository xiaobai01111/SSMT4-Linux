//! 首装接单与父任务发布；只读状态不会在这里分配编号。

use super::{Database, Record, Service, Slot, State, invalid, layout, manifest, registry, status::require_game, task_record};
use crate::server::{download::object_identity, game_install::imports, proton::DownloadJob, task_cache};
use std::io;

// 成功登记与已受理任务都可重读，不依赖已回收的安装缓存。
pub(crate) enum Enqueued {
    Active(Box<DownloadJob>),
    Installed(i64),
}

impl Enqueued {
    fn active(slot: &Slot, db: &Database, key: (&str, &str)) -> io::Result<Self> {
        let choice = &slot.record.selection;
        // 重复提交只能合并同一发布项，不能更改已冻结的渠道和画质。
        if key != (&choice.channel, &choice.quality) {
            return Err(io::Error::other("此游戏已有不同选项的安装任务"));
        }
        Ok(Self::Active(Box::new(slot.snapshot(db)?)))
    }
}

impl Service {
    fn existing(state: &State, game: &str, key: (&str, &str)) -> io::Result<Option<Enqueued>> {
        state.require_open()?;
        if state.maintenance.running(game) {
            return Err(io::Error::other("此游戏的维护操作尚未结束"));
        }
        let db = state.receipts.read_connection().map_err(io::Error::other)?;
        // 导入不是下载任务；已有关联时不能回执一个不存在的首装任务。
        if imports::lookup(db, game)?.is_some() {
            return Err(io::Error::other("此游戏已关联外部目录，请先解除关联再安装"));
        }
        if let Some(done) = registry::lookup(db, game)? {
            return Ok(Some(Enqueued::Installed(done.job_id)));
        }
        state.game(game).map(|slot| Enqueued::active(slot, &state.receipts, key)).transpose()
    }

    pub(crate) fn enqueue(&self, game: &str, key: (&str, &str)) -> io::Result<Enqueued> {
        require_game(game)?;
        // 重复提交优先返回原任务，不因旧清单已撤下而破坏断点续传。
        if let Some(known) = Self::existing(&*self.lock()?, game, key)? {
            return Ok(known);
        }
        let options = manifest::options(self.install_source(game)?, game)?;
        let selection = options
            .releases
            .into_iter()
            .find(|choice| (choice.channel.as_str(), choice.quality.as_str()) == key)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "来源未发布所选渠道和画质"))?;
        let mut state = self.lock()?;
        // 验证资源期间释放了状态锁，落盘前再次排除其他窗口已提交的安装或导入。
        match Self::existing(&state, game, key)? {
            Some(known) => Ok(known),
            None => self.submit(&mut state, game, (options.folder, options.revision, selection)),
        }
    }

    fn submit(
        &self,
        state: &mut State,
        game: &str,
        (folder, revision, selection): (String, String, manifest::Choice),
    ) -> io::Result<Enqueued> {
        let db = state.receipts.read_connection().map_err(io::Error::other)?;
        let id = layout::allocate(&self.root, db)?;
        let (_, dir) = task_cache::open_task(&self.root, id)?;
        // 首条父日志不包含下载凭据，写入返回之前没有任何子文件可派发。
        let record = Record {
            id,
            game_id: game.into(),
            selection,
            folder,
            revision,
            phase: "queued".into(),
            directory: object_identity(&dir)?,
            first_transfer: None,
            transfer_count: 0,
            snowflake_transfers: false,
            total: None,
            received: 0,
            attempt: None,
            error: None,
            settled: false,
            plan_sha256: None,
        };
        record.validate(id)?;
        // 独占编号在发布前再次核验，防止覆盖宿主已经持有的父槽。
        if state.active.contains_key(&id) {
            return Err(invalid());
        }
        task_record::save(db, (id, &dir), &record)?;
        crate::logging::business::phase("game_install", (id, Some(game)), ("new", "queued", None));
        let slot = Slot::new(dir, record);
        slot.sample(&state.receipts, true)?;
        let row = slot.public();
        state.maintenance.forget(game);
        // 工人收到通知时，可从活动表读取同一份已经持久化的父记录。
        state.active.insert(id, slot);
        self.wake.notify_all();
        Ok(Enqueued::Active(Box::new(row)))
    }
}
