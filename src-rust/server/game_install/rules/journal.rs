//! 一次安装代次只允许一套活动规则，
//! 完整原件和目标都先落盘，再切换正文。

use super::{
    disk::{self, Blob},
    invalid,
    model::{Action, FileAction},
};
use crate::server::{
    download::DownloadManager,
    game_install::{manifest, registry::Installed},
    task_cache,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
};

// 日志最后一次原子替换决定当前方向，
// 目录内单有备份不表示规则已生效。
const NAME: &str = "receipt.json";
#[derive(Serialize, Deserialize)]
pub(super) struct Change {
    // None 表示该侧不应有文件，空文件仍有自己的 Blob。
    pub before: Option<Blob>,
    pub after: Option<Blob>,
}

impl Change {
    fn replace_asset(&mut self, mut blob: Blob) {
        blob.mode = self.after.as_ref().map_or(blob.mode, |old| old.mode);
        self.after = Some(blob);
    }
}
#[derive(PartialEq, Serialize, Deserialize)]
pub(super) enum Phase {
    Applying,
    Applied,
    Restoring,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Journal {
    plan: String,
    pub revision: String,
    pub phase: Phase,
    pub launcher: Option<String>,
    #[serde(default)]
    pub steam_deck: bool,
    // 顺序单独记录，多个字段动作命中同一文件时仍只需一次原子写入。
    #[serde(default)]
    moves: Vec<(String, String)>,
    order: Vec<String>,
    pub files: BTreeMap<String, Change>,
    // 旧回执只有文件凭据，不根据当前资源补猜动作。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_actions: Vec<FileAction>,
}

impl Journal {
    // 绑定原安装计划的摘要，重装后不能复用旧任务的改写权限。
    pub fn new(row: &Installed, revision: String) -> Self {
        Self {
            plan: row.plan_sha256.clone(),
            revision,
            phase: Phase::Applying,
            launcher: None,
            steam_deck: false,
            moves: Vec::new(),
            order: Vec::new(),
            files: BTreeMap::new(),
            file_actions: Vec::new(),
        }
    }

    // 重开时先核对安装代次和每个登记路径，再接受回执中的顺序。
    pub fn load(store: &File, row: &Installed) -> io::Result<Option<Self>> {
        let saved = task_cache::load::<Self>(store, NAME.as_ref())?;
        if let Some(j) = &saved {
            if j.plan != row.plan_sha256 || j.order.len() != j.files.len() {
                return Err(invalid("风控回执不属于本次安装"));
            }
            for path in &j.order {
                manifest::validate_path(path)?;
                j.change(path)?;
            }
        }
        Ok(saved)
    }

    fn save(&self, store: &File) -> io::Result<()> {
        task_cache::save(store, NAME.as_ref(), self)
    }

    fn change(&self, path: &str) -> io::Result<&Change> {
        let change = self.files.get(path);
        change.ok_or_else(|| invalid("风控回执缺少文件记录"))
    }

    // 同一路径的后续动作从上一动作的暂存结果继续编辑。
    fn touch(&mut self, dirs: (&File, &File), path: &str) -> io::Result<&mut Change> {
        use std::collections::btree_map::Entry;
        match self.files.entry(path.to_owned()) {
            Entry::Occupied(entry) => Ok(entry.into_mut()),
            Entry::Vacant(entry) => {
                let before = disk::capture(dirs.0, path, Some(dirs.1))?;
                self.order.push(path.to_owned());
                Ok(entry.insert(Change { after: before.clone(), before }))
            }
        }
    }

    fn modify(&mut self, dirs: (&File, &File), path: &str, rule: &Action) -> io::Result<()> {
        let file = self.touch(dirs, path)?;
        let old = file.after.as_ref().ok_or_else(|| invalid("文件不存在"))?;
        let mut text = String::new();
        // 配置解析需要完整 UTF-8 文本；
        // 游戏二进制始终使用流式复制。
        let mut input = disk::open_blob(dirs.1, old)?.take(16 * 1024 * 1024 + 1);
        input.read_to_string(&mut text)?;
        if input.limit() == 0 {
            return Err(invalid("配置文件超过 16 MiB"));
        }
        file.after = Some(disk::text_blob(dirs.1, &super::edit::apply(rule, &text)?, old.mode)?);
        Ok(())
    }

    // 先为目标名称验证空位，再消费原名，失败时正文还未移动。
    pub(super) fn disable(&mut self, dirs: (&File, &File), path: &str) -> io::Result<()> {
        let destination = format!("{path}.disable");
        if self.touch(dirs, &destination)?.after.is_some() {
            return Err(invalid(format!("{destination} 已存在")));
        }
        let old = self.touch(dirs, path)?.after.take().ok_or_else(|| invalid("文件不存在"))?;
        self.touch(dirs, &destination)?.after = Some(old);
        self.moves.push((path.to_owned(), destination));
        Ok(())
    }

    pub fn stage(&mut self, dirs: (&File, &File), rule: &Action, manager: &DownloadManager) -> io::Result<()> {
        match rule {
            Action::Disable { path } => self.disable(dirs, path),
            Action::Install { path, url, size, sha256 } => {
                let file = self.touch(dirs, path)?;
                file.replace_asset(disk::download(manager, dirs.1, (url, *size, sha256))?);
                Ok(())
            }
            Action::SetField { path, .. } | Action::ReplaceText { path, .. } => self.modify(dirs, path, rule),
            Action::Launcher { path } => {
                self.launcher = Some(path.clone());
                Ok(())
            }
            Action::SteamDeck {} => {
                self.steam_deck = true;
                Ok(())
            }
            Action::Middleware { .. } => Ok(()),
        }
    }

    // 启动器可以由本套下载提供，所以此处才检查最终文件。
    pub fn seal(&mut self, dirs: (&File, &File)) -> io::Result<()> {
        if let Some(path) = self.launcher.clone()
            && self.touch(dirs, &path)?.after.is_none()
        {
            return Err(invalid(format!("缺少启动前置 {path}")));
        }
        self.check(dirs.0, false)?;
        self.save(dirs.1)
    }

    // 提交前和正常还原前先检查全部路径，
    // 任何玩家改动都会在第一笔写入前被报告。
    pub fn check(&self, game: &File, applied: bool) -> io::Result<()> {
        for (path, change) in &self.files {
            let expected = if applied { &change.after } else { &change.before };
            if &disk::capture(game, path, None)? != expected {
                return Err(conflict(path));
            }
        }
        Ok(())
    }

    fn step(&self, dirs: (&File, &File), path: &str, restoring: bool) -> io::Result<()> {
        self.move_at(dirs.0, path, restoring)?;
        let change = self.change(path)?;
        let observed = disk::capture(dirs.0, path, None)?;
        let (from, to) = if restoring { (&change.after, &change.before) } else { (&change.before, &change.after) };
        // 中断后只接受原态或目标态，其他内容必须留在现场。
        if &observed == to {
            return Ok(());
        }
        if &observed != from {
            return Err(conflict(path));
        }
        disk::publish(dirs, path, to.as_ref())
    }

    // 重复确认已完成的修订只验证当前内容，绝不二次替换文本。
    // 纯改名只触发一次内核操作；
    // 同一路径有其他修改时以已验证的整套最终内容结算。
    fn move_at(&self, game: &File, path: &str, restoring: bool) -> io::Result<()> {
        for (from, to) in self.moves.iter().filter(|(from, to)| from == path || to == path) {
            let original = self.change(from)?;
            let disabled = self.change(to)?;
            if original.after.is_some() || disabled.before.is_some() || original.before != disabled.after {
                continue;
            }
            let (source, target) = if restoring { (to, from) } else { (from, to) };
            if disk::capture(game, source, None)? == original.before && original.before.is_some() {
                disk::move_file(game, source, target)?;
            }
        }
        Ok(())
    }

    pub fn apply(&mut self, dirs: (&File, &File)) -> io::Result<()> {
        // 同一回执只能沿当前方向重放，半途切向会覆盖已还原的路径。
        if self.phase == Phase::Restoring {
            return Err(invalid("上次还原尚未完成，请先还原整套"));
        }
        if self.phase == Phase::Applied {
            return self.check(dirs.0, true);
        }
        for path in &self.order {
            self.step(dirs, path, false)?;
        }
        // 所有目标重新读回后才将整套规则标记为已应用。
        self.check(dirs.0, true)?;
        self.phase = Phase::Applied;
        self.save(dirs.1)
    }

    pub fn restore(&mut self, dirs: (&File, &File)) -> io::Result<()> {
        if self.phase == Phase::Applied {
            self.check(dirs.0, true)?;
        }
        // 先持久化还原方向，断电后不会再把已还原的文件误当待应用。
        self.phase = Phase::Restoring;
        self.save(dirs.1)?;
        // 倒序还原让后执行的路径变更先退出。
        for path in self.order.iter().rev() {
            self.step(dirs, path, true)?;
        }
        self.check(dirs.0, false)?;
        // 原件仍在，直至所有游戏路径都已回到最初状态。
        task_cache::remove_at(dirs.1, NAME)?;
        disk::clean(dirs.1)
    }
}

fn conflict(path: &str) -> io::Error {
    invalid(format!("风控文件状态冲突：{path}"))
}
