//! 按不可变提交保存远端清单和游戏摘要，每次检测重新与本机账本和文件状态比较。

use super::{
    Store, game,
    gate::{IndexPlan, probe_version, read_index},
    git_source::Source,
    invalid,
    ledger::Ledger,
    manifest::{INDEX, child_id},
    templates,
};
use crate::server::{database::CacheEntry, resource_version::ResourceVersion};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, io};

pub(super) const WORKTREE: &str = "worktree";

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    Synced,
    Pending,
    RemoteNewer,
    NotRegistered,
    LocalNewer,
    NotIndexed,
    IndexBlocked,
    RolledBack,
}

impl Status {
    // 版本差异与新增登记授权分别判断，旧索引不能使本地降级。
    fn manifest(local: Option<ResourceVersion>, target: ResourceVersion, permitted: bool) -> Self {
        match local {
            Some(version) if version == target => Self::Synced,
            Some(version) if version > target => Self::LocalNewer,
            _ if !permitted => Self::IndexBlocked,
            None => Self::NotRegistered,
            Some(_) => Self::RemoteNewer,
        }
    }

    fn pending(self) -> bool {
        matches!(self, Self::Pending | Self::RemoteNewer | Self::NotRegistered)
    }
}

pub(super) fn worktree(store: &Store) -> io::Result<Value> {
    let package = store.package()?;
    let mut remote: Map<String, Value> = package.resources().iter().map(|(id, version)| (id.clone(), json!(version))).collect();
    let mut games = Map::new();
    for (folder, version) in game::worktree_versions(store)? {
        remote.insert(format!("Game/{folder}"), version);
        games.insert(folder, false.into());
    }
    // 沿用桌面回执格式，但工作树没有可确认发布的提交。
    let statuses: BTreeMap<_, _> = remote.keys().map(|key| (key, Status::Synced)).collect();
    Ok(json!({
        "package": package, "commit": WORKTREE, "origin": WORKTREE,
        "remote": remote, "available": false, "games": games, "statuses": statuses
    }))
}

// 按交付目录排序后计算整体摘要，游戏同版本重新交付或文件缺失都能使旧票据失效。
fn game_stamp(games: &BTreeMap<String, String>) -> io::Result<String> {
    Ok(templates::digest(&serde_json::to_vec(games)?))
}

pub(super) struct Local {
    ledger: Ledger,
    games: BTreeMap<String, String>,
}

impl Local {
    // 文件摘要和账本在同一把资源锁内取得，随后释放锁才可查询网络。
    pub(super) fn snapshot(store: &Store) -> io::Result<Self> {
        Ok(Self { ledger: store.package()?, games: game::stamps(store)? })
    }
}

// 只读工作树不要求交付描述符，预览直接复核工作树显示的游戏版本。
pub(super) fn matches_games(store: &Store, preview: &Value) -> io::Result<bool> {
    if store.disk.is_worktree() {
        return Ok(worktree(store)? == *preview);
    }
    Ok(preview["gameStamp"] == game_stamp(&game::stamps(store)?)?)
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

    // 清单版本保留原始整数和点分类型，比较和实际发布共用总索引门禁。
    fn manifests(&self, ledger: &Ledger) -> io::Result<BTreeMap<String, Status>> {
        let local = ledger.version(INDEX)?.ok_or_else(|| invalid("本地账本缺少总索引版本"))?;
        let mut statuses: BTreeMap<_, _> = ledger.resources().keys().map(|key| (key.clone(), Status::NotIndexed)).collect();
        statuses.insert("resource".into(), Status::manifest(Some(local), self.index.version, true));
        for path in &self.index.files {
            let key = child_id(path)?;
            let current = ledger.version(path)?;
            let version = self.versions.get(key).ok_or_else(|| invalid(format!("缓存缺少 {path} 的版本")))?;
            let target = ResourceVersion::deserialize(version)?;
            statuses.insert(key.into(), Status::manifest(current, target, self.index.permits_child(local, current)));
        }
        Ok(statuses)
    }

    // 回执同时绑定提交和本地账本，用户确认后仍由发布路径核验源文件。
    pub(super) fn receipt(&self, commit: &str, state: &Local) -> io::Result<Value> {
        let mut statuses = self.manifests(&state.ledger)?;
        // 更新或删除本机游戏后，下次检测立即按新摘要计算差异，不沿用上次的可更新标志。
        let games: BTreeMap<_, _> = self.games.iter().map(|(id, digest)| (id, state.games.get(id) != Some(digest))).collect();
        for (id, changed) in &games {
            statuses.insert(format!("Game/{id}"), if *changed { Status::Pending } else { Status::Synced });
        }
        let available = statuses.values().any(|status| status.pending());
        // 发布只覆盖该提交交付的包，其他本地游戏仍需保留。提前绑定成功后的预期摘要。
        let mut delivered = state.games.clone();
        delivered.extend(self.games.clone());
        Ok(json!({"package": state.ledger, "commit": commit, "remote": self.versions,
            "available": available, "games": games, "statuses": statuses,
            "gameStamp": game_stamp(&state.games)?, "deliveredStamp": game_stamp(&delivered)?}))
    }
}

// 逐项发布成功后，受索引限制的条目和本地较新项仍保留原状态。
pub(super) fn applied(preview: &mut Value, package: &Value) -> io::Result<()> {
    let statuses = preview["statuses"].as_object_mut().ok_or_else(|| invalid("缺少资源同步状态"))?;
    for status in statuses.values_mut() {
        if Status::deserialize(&*status)?.pending() {
            *status = json!(Status::Synced);
        }
    }
    let games = preview["games"].as_object_mut().ok_or_else(|| invalid("缺少游戏同步状态"))?;
    for pending in games.values_mut() {
        *pending = json!(false);
    }
    preview["package"] = package.clone();
    preview["gameStamp"] = preview["deliveredStamp"].clone();
    preview["available"] = json!(false);
    Ok(())
}

// 完整摘要只放在窗口私有票据中。未被仓库收录的本地登记也有独立的展示状态。
pub(super) fn display(mut preview: Value, registered: &Value) -> Value {
    if let Some(fields) = preview.as_object_mut() {
        fields.retain(|key, _| !matches!(key.as_str(), "gameStamp" | "deliveredStamp" | "runtimeDigest" | "runtimeRevision"));
    }
    if let Some(statuses) = preview.get_mut("statuses").and_then(Value::as_object_mut)
        && let Some(games) = registered.as_object()
    {
        for id in games.keys() {
            statuses.entry(format!("Game/{id}")).or_insert(json!(Status::NotIndexed));
        }
    }
    preview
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
    fn only_eligible_items_become_synced_after_publication() -> io::Result<()> {
        let mut remote = Remote::inspect(&SourceReads(Cell::new(0)))?;
        let mut local = Local { ledger: Ledger::new(SemVer([1, 0, 0])), games: BTreeMap::new() };
        // 相邻分量超出 JavaScript 精度时仍能区分本地较新和远端较新。
        let path = "Proton/sources.toml";
        local.ledger.set_version(path, SemVer([1, 0, 9007199254740993]))?;
        remote.versions.insert("Proton".into(), json!("1.0.9007199254740992"));
        assert_eq!(remote.receipt("test", &local)?["statuses"]["Proton"], "localNewer");
        remote.versions.insert("Proton".into(), json!("1.0.9007199254740994"));
        assert_eq!(remote.receipt("test", &local)?["statuses"]["Proton"], "remoteNewer");
        // 同版总索引下普通清单和游戏可以各自升级，回执必须与下次检测一致。
        remote.games.insert("demo".into(), "digest".into());
        let mut preview = remote.receipt("test", &local)?;
        assert_eq!(preview["available"], true);
        assert_eq!(preview["statuses"]["Game/demo"], "pending");
        local.ledger.set_version(path, SemVer([1, 0, 9007199254740994]))?;
        applied(&mut preview, &json!(local.ledger))?;
        local.games = remote.games.clone();
        assert_eq!(preview, remote.receipt("test", &local)?);
        assert_eq!(preview["statuses"]["Proton"], "synced");
        assert_eq!(preview["statuses"]["Game/demo"], "synced");
        Ok(())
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
