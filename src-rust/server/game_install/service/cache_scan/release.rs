//! 只解绑在父任务、向导和子传输锁内重新认领的介质叶。
//! 没有持久凭据的旧任务仍按单叶路径复核，不能借用新组授权。

use super::{Game, Inventory, Usage, frozen, invalid, media_receipts::ReceiptSet, object_identity, task_cache, transfer_slots};
use crate::server::{
    cache_management::{Observation, Release, Source},
    download::DownloadManager,
    game_install::{
        installer,
        service::{Service, State},
    },
};
use rusqlite::{Connection, Statement};
use std::{
    cell::RefCell,
    fs::File,
    io,
    path::{Component, Path},
    sync::{MutexGuard, TryLockError},
};

// 租约由外层回调持有；借用期结束后不能继续使用本次已核验的凭据。
pub(crate) struct GameRelease<'a> {
    root: &'a Path,
    game: &'a Game,
    receipts: &'a ReceiptSet,
    // 单点语句在组所用的读事务内编译，不为每个选中叶重建。
    point: RefCell<Statement<'a>>,
    usage: Usage,
    retired_slots: bool,
}

pub(crate) struct LockedGameRelease<'a, 'group, 'request> {
    proof: &'a GameRelease<'group>,
    // 序号只对本次已取分片锁的请求切片有效。
    requests: &'a [Release<'request>],
}

impl Service {
    pub(crate) fn cache_release(&self, manager: &DownloadManager, root: &Path, request: &Release<'_>) -> io::Result<bool> {
        let id = self.release_id(root, request)?;
        let state = self.inactive(id)?;
        let mut found = request.inventory(root)?;
        let Some(game) = current_game(root, id, found.database())? else {
            return Ok(false);
        };
        available(&state, &game.record.game_id)?;
        // 租约直到下层解绑返回才释放，与本次持有的宿主锁覆盖同一段时序。
        let _wizard = wizard_lease(&game)?;
        let at = (root, request);
        let member = selected_member(&game, at, &found)?;
        let mut unlink = || release_leaf(&game, at, &mut found);
        if let Some(task) = member {
            return manager.with_cache_transfer(root, task, unlink);
        }
        unlink()
    }

    pub(crate) fn with_cache_release_group<T>(
        &self,
        root: &Path,
        first: &Release<'_>,
        action: impl FnOnce(Option<&GameRelease<'_>>) -> io::Result<T>,
    ) -> io::Result<T> {
        let id = self.release_id(root, first)?;
        let state = self.inactive(id)?;
        let found = first.inventory(root)?;
        let db = found.database().ok_or_else(|| found.database_error())?;
        // 同一读事务绑定整组账本和所有选中行；锁同时约束宿主与独立向导。
        let view = db.unchecked_transaction().map_err(io::Error::other)?;
        if let Some(game) = current_game(root, id, Some(&view))?
            && let Some(receipts) = &game.receipts
        {
            available(&state, &game.record.game_id)?;
            let _wizard = wizard_lease(&game)?;
            let usage = receipts.prove(&game, &view)?;
            return action(Some(&GameRelease {
                root,
                game: &game,
                receipts,
                point: RefCell::new(ReceiptSet::point(&view)?),
                usage,
                retired_slots: transfer_slots::available(&game, &view, usage)?,
            }));
        }
        // 旧流程沿用逐叶复核，须先交还本次状态锁和只读事务。
        drop(view);
        drop(state);
        action(None)
    }

    fn release_id(&self, root: &Path, request: &Release<'_>) -> io::Result<i64> {
        // 运行中的宿主只能管理自身的任务根，迁移后的旧快照不转给另一套服务。
        request.expected.claim.owner.task.filter(|_| root == self.root).ok_or_else(invalid)
    }

    fn inactive(&self, id: i64) -> io::Result<MutexGuard<'_, State>> {
        // 控制、领单和维护接单同用此锁。未退出的槽位继续拥有恢复介质。
        let state = self.state.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => busy(),
            TryLockError::Poisoned(_) => io::Error::other(crate::UiIssue::new("cache.reason.gameTaskLockInvalid", "游戏任务状态锁异常")),
        })?;
        state.require_open()?;
        if state.active.contains_key(&id) {
            return Err(busy());
        }
        Ok(state)
    }
}

impl<'group> GameRelease<'group> {
    pub(crate) fn lock_members<'a, 'request, T>(
        &'a self,
        manager: &DownloadManager,
        requests: &'a [Release<'request>],
        action: impl FnOnce(&LockedGameRelease<'a, 'group, 'request>) -> io::Result<T>,
    ) -> io::Result<T> {
        // 只为本批快照请求取子锁；子任务实际归属仍由锁内的唯一行决定。
        let members = requests.iter().filter_map(|request| release_role(request).and_then(receipt_member).transpose());
        // 不保留同组所有传输句柄，只锁实际提交的分片。
        manager.with_cache_transfers(self.root, members, || {
            // 外层长租约不会固定目录项名称；每批仍要拒绝换绑任务或向导锁。
            let (_, named) = task_cache::open_task(self.root, self.game.record.id)?;
            if object_identity(&named)? != self.game.record.directory {
                return Err(invalid());
            }
            self.receipts.named_wizard(self.game)?;
            action(&LockedGameRelease { proof: self, requests })
        })
    }
}

impl GameRelease<'_> {
    fn candidate(&self, relative: &Path, directory: bool) -> io::Result<Option<(Observation, File, File)>> {
        if !directory {
            return self.receipts.pin_leaf(self.game, &mut self.point.borrow_mut(), (relative, self.usage));
        }
        // 目录没有介质行；授权来自冻结成员范围与已完成的退役记录。
        if !self.retired_slots {
            return Err(invalid());
        }
        transfer_slots::pin(self.game, (relative, self.usage))
    }
}

impl LockedGameRelease<'_, '_, '_> {
    pub(crate) fn pin_leaf<T>(
        &self,
        index: usize,
        action: impl FnOnce(&Observation, &File, &File) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        // 序号只能指向实际取过分片锁的请求，不能借本批授权清理另一叶。
        let request = self.requests.get(index).ok_or_else(invalid)?;
        let GameRelease { root, game, .. } = self.proof;
        request.check_root(root)?;
        let expected = request.expected;
        if expected.claim.owner.source != Source::GameInstall || expected.claim.owner.task != Some(game.record.id) {
            return Err(invalid());
        }
        let relative = expected.path.strip_prefix(&game.path).map_err(|_| invalid())?;
        let found = self.proof.candidate(relative, expected.stamp.directory)?;
        // 同一次清理重复提交时，消失的原叶不是领取新对象的机会。
        let Some((fresh, parent, held)) = found else {
            return Ok(None);
        };
        // 角色也编码在业务键内；换绑子任务不得借另一把分片锁过关。
        if fresh.path != expected.path || fresh.claim.key != expected.claim.key || fresh.stamp != expected.stamp {
            return Err(invalid());
        }
        action(&fresh, &parent, &held).map(Some)
    }
}

fn available(state: &State, game: &str) -> io::Result<()> {
    // 同一游戏的重新安装和维护都受真实宿主状态保护，拒绝与其同时执行。
    if state.game(game).is_some() || state.maintenance.running(game) {
        return Err(busy());
    }
    Ok(())
}

fn busy() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, crate::UiIssue::new("cache.reason.gameCacheInUse", "游戏任务或维护仍可能使用缓存"))
}

fn current_game(root: &Path, id: i64, db: Option<&Connection>) -> io::Result<Option<Game>> {
    // 调用者先核对活动数据盘。只在同一卷的任务目录消失时视作已无正文。
    match Game::load(root, id, db) {
        Ok(None) => Err(invalid()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result,
    }
}

fn wizard_lease(game: &Game) -> io::Result<Option<File>> {
    // 监督器独立于下载宿主；已归档的执行锁还须核对为当年的原锁。
    let lease = installer::cache_lease(&game.directory, game.record.attempt.is_some())?;
    if let Some(receipts) = &game.receipts {
        receipts.check_lease(lease.as_ref())?;
    }
    Ok(lease)
}

fn selected_member(game: &Game, (root, request): (&Path, &Release<'_>), found: &Inventory) -> io::Result<Option<i64>> {
    // 选中的键仅决定持哪把子锁；原凭据必须在锁内整组复核才允许解绑。
    let role = release_role(request)?;
    if game.receipts.is_some() {
        return receipt_member(role);
    }
    legacy_member(game, (root, role), found)
}

fn release_role<'a>(request: &'a Release<'_>) -> io::Result<&'a str> {
    request.expected.claim.key.split('/').nth(2).ok_or_else(invalid)
}

fn receipt_member(role: &str) -> io::Result<Option<i64>> {
    role.strip_prefix("receipt-member-")
        .or_else(|| role.strip_prefix(transfer_slots::ROLE))
        .map(|id| id.parse::<i64>().map_err(|_| invalid()))
        .transpose()
}

fn legacy_member(game: &Game, (root, role): (&Path, &str), found: &Inventory) -> io::Result<Option<i64>> {
    // 老快照的成员键含序号而非 taskID；只准从同代冻结编号范围换算真实锁。
    let Some(member) = role.strip_prefix("member-") else {
        return Ok(None);
    };
    let (index, _) = member.split_once('-').ok_or_else(invalid)?;
    let index = index.parse::<usize>().map_err(|_| invalid())?;
    let db = found.database().ok_or_else(|| found.database_error())?;
    let (plan, _) = frozen(root, (&game.directory, &game.record), db)?;
    Ok(Some(plan.id_at(index)?.0))
}

fn release_leaf(game: &Game, (root, request): (&Path, &Release<'_>), found: &mut Inventory) -> io::Result<bool> {
    if request.expected.stamp.directory {
        let db = found.database().ok_or_else(|| found.database_error())?;
        return transfer_slots::release(game, db, request);
    }
    let relative = request.expected.path.strip_prefix(&game.path).map_err(|_| invalid())?;
    let name = relative.file_name().ok_or_else(invalid)?;
    let parent = local_parent(game.directory.try_clone()?, relative)?;
    // 缺失只在已固定目录下成立；父目录换绑或业务归属变化都须报错。
    let Some(file) = task_cache::open_record(&parent, name)? else {
        return Ok(false);
    };
    // 整组复核挂载、兄弟介质及成功结算；不能仅用之前选中的单份证明解绑。
    game.collect(root, found)?;
    let fresh = request.find(found)?;
    // 直到共用解绑接口执行完毕，父任务和已取得的子传输锁始终在作用域内。
    request.unlink(fresh, &parent, &file)
}

pub(super) fn local_parent(mut parent: File, path: &Path) -> io::Result<File> {
    // 游戏候选可能是嵌套布局。逐级拒绝链接和挂载，固定叶所在的实际父目录。
    // 目录层级来自已认领叶的受限相对路径，不能用界面目录或盘外目标补充。
    for piece in path.parent().ok_or_else(invalid)?.components() {
        let Component::Normal(name) = piece else {
            return Err(invalid());
        };
        parent = task_cache::local_child(&parent, name)?;
    }
    Ok(parent)
}
