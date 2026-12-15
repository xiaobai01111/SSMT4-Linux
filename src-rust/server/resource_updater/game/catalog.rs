//! 查询仅展示已登记资源；开发工作树可独立读，不能把结果写入生产数据库。

use super::{FILE_LIMIT, Store, files, invalid, model, registry};
use crate::server::filesystem::{descriptor, open_existing};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io,
    path::PathBuf,
};

// 开发版本只读游戏配置；不以交付摘要或登记缓存掩盖当前工作树的修改。
pub(in crate::server::resource_updater) fn worktree_versions(store: &Store) -> io::Result<serde_json::Map<String, serde_json::Value>> {
    let root = store.disk.existing_games()?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "开发资源缺少 Game 目录"))?;
    registry::worktree(&root, registry::configuration)?
        .into_iter()
        .map(|game| Ok((game.folder, serde_json::to_value(game.version)?)))
        .collect()
}

// 启动配置和导入器仅需身份与名称，不读取整套图像和清单。
pub(in crate::server) fn worktree_names() -> io::Result<Option<BTreeMap<String, String>>> {
    let Some(path) = crate::development_resources() else { return Ok(None) };
    let root = files::directory(&open_existing(path)?, "Game")?;
    let names = registry::worktree(&root, registry::configuration)?.into_iter().map(|game| (game.id, game.name)).collect();
    Ok(Some(names))
}

// 首页写入和资源启动复用同一个登记来源。开发时只认当前工作树，安装后只认活动资源表。
pub(in crate::server) fn require_resource(db: &rusqlite::Connection, id: &str) -> io::Result<()> {
    let present = if let Some(names) = worktree_names()? {
        names.contains_key(id)
    } else {
        let sql = "SELECT EXISTS(SELECT 1 FROM game_resources WHERE id=?1)";
        db.query_row(sql, [id], crate::server::database::first_column).map_err(io::Error::other)?
    };
    present.then_some(()).ok_or_else(|| io::Error::other("找不到此游戏的登记。"))
}

// 相对路径仍供命令行使用；新展示的绝对路径不会写回数据库。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CatalogEntry {
    #[serde(flatten)]
    game: model::Game,
    icon_path: PathBuf,
    background_path: PathBuf,
}

impl CatalogEntry {
    // 首页只使用稳定标识和展示字段。系统路径不能无损编码时不交付错位的图像。
    fn public(&self) -> io::Result<Value> {
        let icon = serde_json::to_value(&self.icon_path)?;
        let background = serde_json::to_value(&self.background_path)?;
        Ok(json!({
            "id":self.game.id, "name":self.game.name, "revision":self.game.revision,
            "iconPath":icon, "backgroundPath":background, "hasBackground":!self.background_path.as_os_str().is_empty()
        }))
    }

    fn with_root(game: model::Game, root: &std::path::Path) -> Self {
        let folder = root.join(&game.folder);
        // 空入口不是包目录，渲染器用空字符串区分未登记的背景。
        let background_path = if game.background.is_empty() { PathBuf::new() } else { folder.join(&game.background) };
        let mut icon_path = folder;
        icon_path.push(&game.icon);
        Self { game, icon_path, background_path }
    }
}

fn entries() -> io::Result<Vec<CatalogEntry>> {
    let super::super::Access::Ready(mut store) = Store::access_user()? else {
        // 缺失期间保留旧登记作为证据，但不向首页提供已经读不到的条目。
        return Ok(Vec::new());
    };
    let games = if store.disk.is_worktree() {
        registry::worktree(&store.disk.games()?, registry::from_folder)?
    } else {
        store.initialize_games()?;
        registry::list(&mut store.db)?
    };
    if games.is_empty() {
        return Ok(Vec::new());
    }
    // 锁住活动资源根后再转换展示地址，不从展示地址反查资源根。
    let root = fs::read_link(descriptor(store.disk.root()))?.join("Game");
    Ok(games.into_iter().map(|game| CatalogEntry::with_root(game, &root)).collect())
}

fn desktop(games: &[CatalogEntry]) -> io::Result<Value> {
    // 成功日志与展示列表使用同一轮登记，避免并发同步导致数量不一致。
    let value = games.iter().map(CatalogEntry::public).collect::<io::Result<Vec<_>>>()?;
    Ok(json!({"value":value, "log":["DEBUG","catalog_loaded",format!("游戏库登记项：{}", games.len())]}))
}

pub(in crate::server::resource_updater) fn list() -> io::Result<Value> {
    // 命令行仍可读取相对路径和完整安装信息。
    let games = entries()?;
    if crate::server::window_operation_id().is_some() {
        return desktop(&games);
    }
    Ok(serde_json::to_value(games)?)
}

// 展示路径不是读取凭据；读图接口独立解析登记并校验实际内容。
pub(in crate::server::resource_updater) fn artwork(id: &str, role: &str, out: impl io::Write) -> io::Result<()> {
    let mut store = Store::for_user()?;
    let (root, games) = artwork_catalog(&mut store)?;
    let game = games.into_iter().find(|g| g.id == id).ok_or_else(|| invalid("游戏未登记"))?;
    let relative = artwork_path(&game, role)?;
    let root = match root {
        Some(root) => root,
        None => store.disk.games()?,
    };
    let dir = files::directory(&root, &game.folder)?;
    let bytes = files::read_data(&dir, relative, FILE_LIMIT)?;
    // 原始字节已固定。位图校验和向窗口写出回执无需继续占用活动资源写锁。
    drop(store);
    model::validate_data(relative, &bytes)?;
    crate::server::game_media::bitmap::reply(&bytes, out)
}

// 页面只选择角色和游戏，不能指定磁盘路径。
fn artwork_path<'a>(game: &'a model::Game, role: &str) -> io::Result<&'a str> {
    let relative = match role {
        "icon" => &game.icon,
        "background" => &game.background,
        _ => return Err(invalid("无效游戏图像类型")),
    };
    if !model::component(&game.folder) || !model::picture(relative) {
        return Err(invalid("已登记游戏图像路径无效"));
    }
    Ok(relative)
}

// 生产入口在确认登记和角色之后才打开游戏根；开发则直接借当前工作树。
fn artwork_catalog(store: &mut Store) -> io::Result<(Option<File>, Vec<model::Game>)> {
    if store.disk.is_worktree() {
        let root = store.disk.games()?;
        let games = registry::worktree(&root, registry::configuration)?;
        return Ok((Some(root), games));
    }
    Ok((None, registry::list(&mut store.db)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_catalog_omits_installation_metadata() -> io::Result<()> {
        // 背景未登记时保留空路径。内部相对路径、清单和安装细节只属于 CLI。
        for background in ["", "bg.webp"] {
            let game = model::Game {
                id: "demo".into(),
                folder: "示例".into(),
                name: "游戏".into(),
                version: super::super::GameVersion::Legacy(3),
                catalog: "manifests/index.json".into(),
                icon: "icon.png".into(),
                background: background.into(),
                channels: vec!["test".into()],
                default_channel: "test".into(),
                default_quality: "full".into(),
                revision: "v1".into(),
            };
            let entry = CatalogEntry::with_root(game, std::path::Path::new("/Game"));
            let reply = desktop(&[entry])?;
            let path = if background.is_empty() { "" } else { "/Game/示例/bg.webp" };
            assert_eq!(
                reply["value"],
                json!([{"id":"demo","name":"游戏","revision":"v1","iconPath":"/Game/示例/icon.png",
                "backgroundPath":path,"hasBackground":!background.is_empty()}])
            );
            assert_eq!(reply["log"], json!(["DEBUG", "catalog_loaded", "游戏库登记项：1"]));
        }
        // 空库也签回一份有效列表，调用方可撤销之前登记过的所有入口。
        assert_eq!(desktop(&[])?["value"], json!([]));
        Ok(())
    }
}
