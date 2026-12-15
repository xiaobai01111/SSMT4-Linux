//! 导入只登记用户选择的正文，不能替换或扩大受管安装的权限。

use super::{Service, State, manifest, registry, status::require_game};
use crate::server::game_install::prefix_launcher::PrefixLauncher;
use crate::server::game_install::{guard, imports};
use std::{borrow::Cow, io, path::Path, sync::MutexGuard};

// 资源租约释放后，发布只携带本次确认的路径和启动策略。
struct Target<'a> {
    folder: String,
    entry: Cow<'a, str>,
    launcher: Option<PrefixLauncher>,
    associated: Option<i64>,
}

impl Service {
    pub(crate) fn bind_game_directory(&self, game: &str, root: &Path, selection: (&str, &str)) -> io::Result<()> {
        require_game(game)?;
        // 与启动、Mod 发布和维护持同一游戏锁，直到映射和登记均提交。
        let _lease = guard::game(game)?;
        let Target { folder, entry, launcher, associated } = self.import_target(game, selection)?;
        // 发布前重查队列；上面的资源校验不阻塞同一宿主的其他任务。
        let mut state = self.idle_import(game)?;
        let db = state.receipts.connection().map_err(io::Error::other)?;
        let spec = imports::Spec {
            game,
            folder: &folder,
            root,
            channel: selection.0,
            entry: &entry,
            explicit_entry: !selection.1.is_empty(),
            launcher: launcher.as_ref(),
            associated,
        };
        imports::bind(db, &self.root, spec)?;
        self.queue_update_retirement(&mut state);
        Ok(())
    }

    fn import_target<'a>(&self, game: &str, selection: (&str, &'a str)) -> io::Result<Target<'a>> {
        let records = {
            let state = self.idle_import(game)?;
            let db = state.receipts.read_connection().map_err(io::Error::other)?;
            (registry::lookup(db, game)?, imports::lookup(db, game)?)
        };
        match records {
            (Some(row), _) => Target::associate(row, selection),
            (_, Some(binding)) => Target::correct(binding, selection),
            _ => {
                // 只为首次登记读取资源，已冻结的渠道不随在线发行版本变化。
                let source = self.install_source(game)?;
                let entry = manifest::import_entry(&source, game, selection)?;
                let launcher = source.prefix_launcher(selection.0).flatten().cloned();
                Ok(Target { folder: source.folder, entry, launcher, associated: None })
            }
        }
    }

    // 撤销不要求原盘在线，只根据游戏与登记代次解除绑定。
    pub(crate) fn forget_game_directory(&self, game: &str, job_id: i64) -> io::Result<()> {
        require_game(game)?;
        let _lease = guard::game(game)?;
        let mut state = self.idle_import(game)?;
        imports::forget(state.receipts.connection().map_err(io::Error::other)?, game, job_id)?;
        self.queue_update_retirement(&mut state);
        Ok(())
    }

    // 下载任务尚未持文件锁的阶段也不能绑定或撤销。
    fn idle_import(&self, game: &str) -> io::Result<MutexGuard<'_, State>> {
        let state = self.lock()?;
        state.require_open()?;
        if state.game(game).is_some() || state.maintenance.running(game) {
            return Err(io::Error::other("游戏安装或维护任务尚未结束"));
        }
        super::check_external_update_idle(state.receipts.read_connection().map_err(io::Error::other)?, game)?;
        Ok(state)
    }
}

impl<'a> Target<'a> {
    fn associate(row: registry::Installed, (channel, entry): (&str, &'a str)) -> io::Result<Self> {
        // C: 收据只证明启动器；官方启动器负责识别用户选中的游戏目录。
        if row.prefix_entry().is_none() {
            return Err(io::Error::other("已有受管安装，不能将其替换为外部游戏目录"));
        }
        if channel != row.channel {
            return Err(io::Error::other("外部目录必须关联到已安装启动器的渠道"));
        }
        Ok(Self { folder: row.folder, entry: Cow::Borrowed(entry), launcher: None, associated: Some(row.job_id) })
    }

    fn correct(binding: imports::Binding, (channel, entry): (&str, &'a str)) -> io::Result<Self> {
        // 手动更正仍沿用原启动策略，选另一渠道必须先解除本次绑定。
        if binding.associated() || binding.channel != channel {
            return Err(io::Error::other("外部目录的安装或渠道已变化，请解除关联后重试"));
        }
        let entry = if entry.is_empty() { Cow::Owned(binding.entry) } else { Cow::Borrowed(entry) };
        Ok(Self { folder: binding.folder, entry, launcher: binding.launcher, associated: None })
    }
}
