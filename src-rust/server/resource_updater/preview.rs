//! 按不可变提交保存远端清单和游戏摘要，每次检测重新与本机账本和文件状态比较。

use super::{
    Store, game,
    gate::{IndexPlan, probe_version, read_index},
    git_source::Source,
    invalid,
    ledger::Ledger,
    manifest::{INDEX, child_id},
};
use crate::server::database::CacheEntry;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, io};

pub(super) const WORKTREE: &str = "worktree";

pub(super) fn worktree(store: &Store) -> io::Result<Value> {
    let mut remote: Map<String, Value> = store.ledger.resources().iter().map(|(id, version)| (id.clone(), json!(version))).collect();
    let mut games = Map::new();
    for (folder, version) in game::worktree_versions(store)? {
        remote.insert(format!("Game/{folder}"), version);
        games.insert(folder, false.into());
    }
    // 沿用桌面回执格式，但工作树没有可确认发布的提交。
    Ok(json!({
        "package": store.ledger, "commit": WORKTREE, "origin": WORKTREE,
        "remote": remote, "available": false, "games": games
    }))
}

pub(super) struct Local {
    ledger: Ledger,
    games: BTreeMap<String, String>,
}

impl Local {
    // 文件摘要和账本在同一把资源锁内取得，随后释放锁才可查询网络。
    pub(super) fn snapshot(store: &Store) -> io::Result<Self> {
        Ok(Self { ledger: store.ledger.clone(), games: game::stamps(store)? })
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Remote {
    index: IndexPlan,
    // 历史版本可能是整数，点分版本保留为字符串。
    versions: Map<String, Value>,
    games: BTreeMap<String, String>,
}

impl Remote {
    // 全部子项都读取成功以后，调用方才会提交新的远端快照。
    pub(super) fn inspect(source: &impl Source) -> io::Result<Self> {
        let latest = probe_version(source, INDEX)?;
        let index = read_index(source, latest)?.index;
        let mut versions = Map::from_iter([("resource".to_owned(), json!(latest))]);
        // 即使本机总索引同版，也保留每个子项在这个提交中的原始版本。
        for path in &index.files {
            versions.insert(child_id(path)?.to_owned(), json!(probe_version(source, path)?));
        }
        let games = game::preview(source, &mut versions)?;
        Ok(Self { index, versions, games })
    }

    pub(super) fn cached(entry: &CacheEntry, commit: &str, fetch: impl FnOnce() -> io::Result<Self>) -> io::Result<Self> {
        // 只保留每个来源最近的完整提交，上一轮失败时不写入半份清单。
        let saved: Option<(String, Self)> = entry.load()?;
        if let Some((_, remote)) = saved.filter(|(sha, _)| sha == commit) {
            return Ok(remote);
        }
        let remote = fetch()?;
        entry.save(&(commit, &remote))?;
        Ok(remote)
    }

    // 回执同时绑定提交和本地账本，用户确认后仍由发布路径核验源文件。
    pub(super) fn receipt(&self, commit: &str, state: &Local) -> io::Result<Value> {
        let local = state.ledger.version(INDEX)?.ok_or_else(|| invalid("本地账本缺少总索引版本"))?;
        // 自动发现允许同版新增子项，沿用发布流程的准入规则。
        let mut available = self.index.version > local;
        for path in &self.index.files {
            available = available || self.index.permits_child(local, state.ledger.version(path)?);
        }
        // 更新或删除本机游戏后，下次检测立即按新摘要计算差异，不沿用上次的可更新标志。
        let games: BTreeMap<_, _> = self.games.iter().map(|(id, digest)| (id, state.games.get(id) != Some(digest))).collect();
        Ok(json!({"package": state.ledger, "commit": commit, "remote": self.versions,
            "available": available || games.values().any(|v| *v), "games": games}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{
        database::Database,
        resource_version::ResourceVersion::{Legacy, SemVer},
    };
    use std::cell::Cell;

    // 固定文件清单用计数器记录每次读取，使跨检测的重复请求可观测。
    struct SourceReads(Cell<usize>);

    impl Source for SourceReads {
        fn read_header_3_lines(&self, _: &str) -> io::Result<Vec<u8>> {
            self.0.update(|n| n + 1);
            Ok(b"version='1.0.0'".to_vec())
        }
        fn read_full_file(&self, _: &str) -> io::Result<Vec<u8>> {
            self.0.update(|n| n + 1);
            Ok(b"version='1.0.0'\nfiles=['Proton/sources.toml']".to_vec())
        }
    }

    #[test]
    fn an_unchanged_commit_uses_the_current_local_ledger() -> Result<(), Box<dyn std::error::Error>> {
        // 临时配置库与真实运维助手共用数据库迁移和持久化代码。
        let dir = tempfile::tempdir()?;
        let db = Database::open_at(&dir.path().join("state.db"))?;
        let entry = db.entry("test-resource")?;
        let source = SourceReads(Cell::new(0));
        let fetch = || Remote::inspect(&source);
        let mut state = Local { ledger: Ledger::new(Legacy(3)), games: BTreeMap::new() };
        // 回执保留本地历史值为整数，远端点分值为字符串。
        let remote = Remote::cached(&entry, "first", fetch)?;
        let preview = remote.receipt("first", &state)?;
        assert_eq!(preview["available"], true);
        assert_eq!(preview["package"]["resources"]["resource"], 3);
        assert_eq!(preview["remote"]["Proton"], "1.0.0");
        // 本机已更新时重新比较账本，三个上游读取（索引头、索引正文、子项版本）都应跳过。
        state.ledger.set_version(INDEX, SemVer([1, 0, 0]))?;
        let saved = Remote::cached(&entry, "first", fetch)?;
        let preview = saved.receipt("first", &state)?;
        assert_eq!(preview["available"], false);
        assert_eq!(preview["package"]["resources"]["resource"], "1.0.0");
        assert_eq!(preview["remote"]["Proton"], "1.0.0");
        assert_eq!(source.0, Cell::new(3));
        // 下一提交第一次读取失败，不得覆盖仍可用的旧提交。
        assert!(Remote::cached(&entry, "second", || Err(io::Error::other("offline"))).is_err());
        Remote::cached(&entry, "first", fetch)?;
        Remote::cached(&entry, "second", fetch)?;
        assert_eq!(source.0, Cell::new(6));
        Ok(())
    }
}
