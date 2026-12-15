//! 从校验过的来源预览动作；一旦写入正文，
//! 后续启动、校验和还原优先使用本地回执。

mod disk;
mod edit;
mod journal;
mod model;
mod requirement;
pub(crate) use requirement::migrate_requirement;
#[cfg(test)]
mod tests;

use super::{
    manifest,
    registry::{self, Installed},
};
use crate::server::{database, download::DownloadManager, filesystem::UserDirs, resource_updater::game::InstallSource, task_cache};
use journal::{Journal, Phase};
use model::Action;
pub(crate) use model::Rules;
use serde_json::{Value, json};
use std::{fmt, fs::File, io};

// 状态目录是游戏目录的同级条目，资源声明无法寻址备份。
const STORE: &str = ".ssmt4-rules";
// 启动与安装预览用同一个旧回执标志选择资源中的变量组。
pub(in crate::server) const LAUNCH_ENVIRONMENT_FLAG: &str = "steamDeck";

fn invalid(message: impl fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

// 资源 ID 本身不能认领安装，旧窗口还必须匹配本次任务号。
pub(crate) fn installed(game: &str, id: i64) -> io::Result<Installed> {
    if !manifest::valid_id(game) {
        return Err(invalid("游戏标识无效"));
    }
    let db = database::for_user()?;
    registry::lookup(db.read_connection().map_err(io::Error::other)?, game)?
        .filter(|r| r.job_id == id)
        .ok_or_else(|| invalid("安装登记已改变，请刷新后重试"))
}

fn location(row: &Installed) -> io::Result<(File, File)> {
    // 每层从当前数据卷打开，搬迁后不会重新打开收据中的旧绝对路径。
    let games = task_cache::local_child(&UserDirs::current()?.open_data_dir()?, "Game".as_ref())?;
    let root = task_cache::local_child(&games, row.job_id.to_string().as_ref())?;
    registry::verified_receipt(&root, row)?;
    let game = task_cache::local_child(&root, row.folder.as_ref())?;
    Ok((root, game))
}

pub(crate) struct Applied {
    store: File,
    saved: Journal,
}

impl Applied {
    // 只有缺少状态目录才视为从未应用，解码失败必须交给调用方。
    pub(crate) fn load(root: &File, row: &Installed) -> io::Result<Option<Self>> {
        let Some(store) = optional(task_cache::local_child(root, STORE.as_ref()))? else {
            return Ok(None);
        };
        Ok(Journal::load(&store, row)?.map(|saved| Self { store, saved }))
    }

    // 先验证当前覆盖层，随后安装校验器使用备份核对发行基线。
    pub(crate) fn verify(&self, game: &File) -> io::Result<()> {
        self.ready()?;
        self.saved.check(game, true)
    }

    pub(super) fn covers(&self, path: &str) -> bool {
        self.saved.files.contains_key(path)
            || self.saved.files.keys().any(|rule| {
                rule.eq_ignore_ascii_case(path)
                    || !(rule.is_ascii() && path.is_ascii()) && manifest::component_key(rule) == manifest::component_key(path)
            })
    }

    pub(super) fn repair_stamp(&self) -> io::Result<String> {
        use sha2::{Digest, Sha256};
        Ok(crate::checksum::hex(Sha256::digest(serde_json::to_vec(&self.saved)?)))
    }

    // 回执持久化在任务根，资源更新不会替换玩家已经接受的启动设置。
    fn launch(self, game: &File) -> io::Result<(Option<String>, bool)> {
        self.ready()?;
        if let Some(path) = &self.saved.launcher {
            let change = self.saved.files.get(path);
            let expected = change.and_then(|c| c.after.as_ref()).ok_or_else(|| invalid("前置回执缺失"))?;
            if disk::capture(game, path, None)?.as_ref() != Some(expected) {
                return Err(invalid(format!("启动前置 {path} 缺失或已改变，请检查游戏设置中的风控处理")));
            }
        }
        Ok((self.saved.launcher, self.saved.steam_deck))
    }

    fn preview(&self) -> Value {
        let phase = match self.saved.phase {
            Phase::Applied => "applied",
            Phase::Applying => "applying",
            Phase::Restoring => "restoring",
        };
        let rules = if self.saved.phase == Phase::Applied { self.saved.file_actions.as_slice() } else { &[] };
        json!({"phase":phase, "revision":self.saved.revision, "paths":self.saved.files.keys().collect::<Vec<_>>(),
            "launcher":self.saved.launcher, "steamDeck":self.saved.steam_deck, "rules":rules, "bytes":"0", "blocked":false})
    }

    fn ready(&self) -> io::Result<()> {
        if self.saved.phase != Phase::Applied {
            return Err(invalid("风控处理尚未完成，请到游戏设置的风控处理继续或还原"));
        }
        Ok(())
    }

    /// 基线继续验证被替换的原件；
    /// 新增文件已由同一回执按应用后的摘要单独核对。
    pub(crate) fn original(&self, path: &str) -> io::Result<Option<(&File, &str)>> {
        let Some(change) = self.saved.files.get(path) else {
            return Ok(None);
        };
        let old = change.before.as_ref().ok_or_else(|| invalid(format!("原始安装文件缺失：{path}")))?;
        if !manifest::hex(&old.sha, 64) {
            return Err(invalid("原件摘要无效"));
        }
        Ok(Some((&self.store, &old.sha)))
    }
}

fn selection(row: &Installed) -> io::Result<(String, Vec<Action>)> {
    let source = InstallSource::for_game(&row.game_id)?;
    let actions = selected_rules(source.rules, row)?;
    Ok((source.revision, actions))
}

fn selected_rules(rules: Rules, row: &Installed) -> io::Result<Vec<Action>> {
    // 已装版本、渠道和画质来自成功收据，不采用资源库最新默认项。
    let choice = manifest::Choice { channel: row.channel.clone(), quality: row.quality.clone(), version: row.version.clone() };
    let actions = rules.select(&choice)?;
    if actions.iter().filter_map(Action::launcher).count() > 1 {
        return Err(invalid("同一套规则只能声明一个启动前置"));
    }
    Ok(actions)
}

pub(crate) fn preview(game: &str, id: i64) -> io::Result<Value> {
    let row = installed(game, id)?;
    let (root, _) = location(&row)?;
    // 即使来源已离线，仍显示已绑定的状态，
    // 并允许用户按本地回执还原。
    if let Some(state) = Applied::load(&root, &row)? {
        return Ok(launch_environment(game, state.preview(), state.saved.steam_deck));
    }
    let (revision, rules) = selection(&row)?;
    // IPC 用十进制字符串显示下载总长，
    // 避免 JS 无法精确表示大整数。
    let bytes: u128 = rules.iter().filter_map(|r| if let Action::Install { size, .. } = r { Some(u128::from(*size)) } else { None }).sum();
    let blocked = rules.iter().any(|a| matches!(a, Action::Middleware { required: true }));
    let has_environment = rules.iter().any(|action| matches!(action, Action::SteamDeck {}));
    let snapshot = json!({"phase":"ready","revision":revision,"bytes":bytes.to_string(),"blocked":blocked,
        "launcher":rules.iter().find_map(Action::launcher),"rules":rules,"paths":[]});
    Ok(launch_environment(game, snapshot, has_environment))
}

// 环境声明的问题单独显示，避免已应用的文件回执无法查看或还原。
fn launch_environment(game: &str, mut snapshot: Value, requested: bool) -> Value {
    if requested {
        match crate::server::game_launch::runtime::preview_install_environment(game, LAUNCH_ENVIRONMENT_FLAG) {
            Ok(vars) => snapshot["launchEnvironment"] = vars,
            Err(error) => snapshot["launchEnvironmentError"] = json!(error.to_string()),
        }
    }
    snapshot
}

// 校验整套可执行性，再分配用于备份和暂存的目录。
fn checked_rules(row: &Installed, revision: &str) -> io::Result<(String, Vec<Action>)> {
    let (current, rules) = selection(row)?;
    if revision != current {
        return Err(invalid("资源修订已变化，请重新预览"));
    }
    if rules.is_empty() {
        return Err(invalid("当前安装没有匹配的规则"));
    }
    if rules.iter().any(|r| matches!(r, Action::Middleware { required: true })) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, crate::UiIssue::new("GAME_RULES_MOD_UNSUPPORTED", "Mod 管理尚未支持")));
    }
    Ok((current, rules))
}

pub(crate) fn apply(row: &Installed, revision: &str, manager: &DownloadManager) -> io::Result<()> {
    let (root, game) = location(row)?;
    if let Some(mut state) = Applied::load(&root, row)? {
        if state.saved.revision != revision {
            return Err(invalid("已应用其他修订，请先还原"));
        }
        return state.saved.apply((&game, &state.store));
    }
    let (current, rules) = checked_rules(row, revision)?;
    let store = task_cache::child(&root, STORE.as_ref())?;
    disk::clean(&store)?;
    // 下载和字段编辑先生成候选，全部成功之后才写事务日志。
    let mut journal = Journal::new(row, current);
    for rule in rules {
        let result = journal.stage((&game, &store), &rule, manager);
        result.map_err(|e| invalid(format!("{}：{e}", rule.path())))?;
        journal.file_actions.extend(rule.into_file_action());
    }
    let executable = journal.files.get(&row.entry);
    if executable.is_some_and(|change| change.after.is_none()) {
        return Err(invalid("不能禁用本次安装的主程序"));
    }
    journal.seal((&game, &store))?;
    journal.apply((&game, &store))
}

pub(crate) fn restore(row: &Installed) -> io::Result<()> {
    let (root, game) = location(row)?;
    if let Some(mut state) = Applied::load(&root, row)? {
        if let Some(path) = &state.saved.launcher {
            // 离线直启也读取同一代前置要求，不让后来安装继承旧游戏路径。
            requirement::remember(row, path)?;
        }
        state.saved.restore((&game, &state.store))?;
    }
    Ok(())
}

// 正式卸载已隔离并清空游戏本体，
// 属于该任务的规则备份也随之回收。
pub(crate) fn forget(root: &File) -> io::Result<()> {
    if let Some(store) = optional(task_cache::local_child(root, STORE.as_ref()))? {
        task_cache::remove_at(&store, "receipt.json")?;
        disk::clean(&store)?;
        rustix::fs::unlinkat(root, STORE, rustix::fs::AtFlags::REMOVEDIR)?;
        root.sync_all()?;
    }
    Ok(())
}

/// 已接受的启动设置即使来源消失仍生效。
/// 旧安装保留离线启动能力。
pub(crate) fn launch(row: &Installed, rules: Option<Rules>) -> io::Result<(Option<String>, bool)> {
    let (root, game) = location(row)?;
    if let Some(state) = Applied::load(&root, row)? {
        return state.launch(&game);
    }
    // 来源缺失可回到安装时的要求，配置损坏则报告原始错误。
    let required = match rules {
        Some(rules) => selected_rules(rules, row)?.into_iter().find_map(|action| action.launcher().map(str::to_owned)),
        None => requirement::offline(&root, row)?,
    };
    if let Some(path) = required {
        return Err(invalid(format!("请在游戏设置的风控处理中应用启动前置 {path}")));
    }
    Ok((None, false))
}
