//! SQLite 只存可重建的游戏库元数据。
//! 路径相对于资源包，数据目录迁移后仍有效。

use super::{
    GameVersion, files,
    model::{Config, DESCRIPTOR, FILE_LIMIT, Game, Package, digest},
};
use crate::server::database::Database;
use rusqlite::{Statement, params};
use std::{collections::BTreeMap, fs::File, io};

/// 本机手动放入的纯数据包也可注册，不要求携带仓库维护工具。
pub(super) fn from_folder(root: &File, name: &str) -> io::Result<Option<Game>> {
    let folder = files::directory(root, name)?;
    let Some((mut game, config, has_prefix_launcher)) = read_configuration(&folder, name)? else {
        return Ok(None);
    };
    // 图标或背景单独被替换时，也要通知前端重新读取资源。
    let mut hashes = vec![super::model::digest(&config)];
    for file in game.entries() {
        let data = files::read_data(&folder, file, FILE_LIMIT)?;
        super::model::validate_data(file, &data)?;
        hashes.push(super::model::digest(&data));
    }
    game.revision = super::model::digest(hashes.join("\n").as_bytes());
    if has_prefix_launcher && let Some(stamp) = package_stamp(&folder, &game.id, &config)? {
        // 带启动授权的资源修订还绑定交付单，普通资源保持原有展示修订。
        game.revision.push(':');
        game.revision.push_str(&stamp);
    }
    Ok(Some(game))
}

fn package_stamp(folder: &File, id: &str, config: &[u8]) -> io::Result<Option<String>> {
    // 散放的游戏信息仍可展示；只有发布描述符与已读配置一致时才固定交付摘要。
    let Some(raw) = files::optional(files::read_data(folder, DESCRIPTOR, super::stage::descriptor_limit()))? else {
        return Ok(None);
    };
    let Ok(package) = Package::from_bytes(&raw) else {
        return Ok(None);
    };
    let matches = package.id == id && package.files.iter().any(|file| file.path == "sources.toml" && file.matches(config));
    Ok(matches.then(|| digest(&raw)))
}

pub(super) fn configuration(root: &File, name: &str) -> io::Result<Option<Game>> {
    Ok(read_configuration(&files::directory(root, name)?, name)?.map(|(game, _, _)| game))
}

fn read_configuration(folder: &File, name: &str) -> io::Result<Option<(Game, Vec<u8>, bool)>> {
    let Some((config, _)) = game_source(folder)? else {
        return Ok(None);
    };
    let parsed = Config::from_bytes(&config)?;
    let has_prefix_launcher = parsed.has_prefix_launcher();
    Ok(Some((Game::from_config(name, parsed)?, config, has_prefix_launcher)))
}

// 运行声明与游戏登记使用相同的目录句柄、大小限制和类型判断。
pub(super) fn game_source(folder: &File) -> io::Result<Option<(Vec<u8>, toml::Table)>> {
    let Some(config) = files::optional(files::read_data(folder, "sources.toml", 1024 * 1024))? else {
        return Ok(None);
    };
    // Game 中也可能有其他类型的资源目录，只注册明确声明为 game 的配置。
    let header: toml::Table = toml::from_slice(&config).map_err(super::invalid)?;
    if header.get("type").and_then(toml::Value::as_str) != Some("game") {
        return Ok(None);
    }
    Ok(Some((config, header)))
}

/// 在改动活动文件前拒绝另一个目录抢占同一游戏 ID。
pub(super) fn check_owner(root: &File, folder: &str, id: &str) -> io::Result<()> {
    for other in files::folders(root)? {
        let dir = files::directory(root, &other)?;
        let Some(bytes) = files::optional(files::read_data(&dir, "sources.toml", 1024 * 1024))? else {
            continue;
        };
        let header: toml::Table = toml::from_slice(&bytes).map_err(io::Error::other)?;
        let same_game =
            header.get("type").and_then(toml::Value::as_str) == Some("game") && header.get("id").and_then(toml::Value::as_str) == Some(id);
        if (other == folder) != same_game {
            return Err(super::invalid(format!("游戏 {id} 与现有目录 {other} 的登记冲突")));
        }
    }
    Ok(())
}

/// 稳定顺序保证重复读取相同包不会产生一次数据库重写。
pub(super) fn scan(root: &File) -> io::Result<Vec<Game>> {
    let mut games = Vec::new();
    for name in files::folders(root)? {
        match from_folder(root, &name) {
            Ok(Some(game)) => games.push(game),
            Ok(None) => (),
            // 手动放入但还未写完的包下次再登记，不阻断其他已完成游戏的展示。
            Err(e) if matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    games.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(games)
}

/// 开发工作区的错误应指出具体文件夹，不当作未登记的生产包跳过。
pub(super) fn worktree(root: &File, load: impl Fn(&File, &str) -> io::Result<Option<Game>>) -> io::Result<Vec<Game>> {
    let mut games = Vec::new();
    for name in files::folders(root)? {
        let game = load(root, &name).map_err(|e| io::Error::new(e.kind(), format!("无法读取开发资源 Game/{name}：{e}")))?;
        match game {
            Some(game) => games.push(game),
            None => require_no_descriptor(root, &name)?,
        }
    }
    games.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    ensure_unique_worktree(&games)?;
    Ok(games)
}

// 正式登记按 ID 索引；开发工作树也不能让两个目录互相遮蔽。
fn ensure_unique_worktree(games: &[Game]) -> io::Result<()> {
    if let Some(pair) = games.windows(2).find(|pair| pair[0].id == pair[1].id) {
        return Err(super::invalid(format!(
            "开发资源 Game/{} 与 Game/{} 使用了相同的游戏标识 {}",
            pair[0].folder, pair[1].folder, pair[0].id
        )));
    }
    Ok(())
}

// 有交付单却没有配置，不能当作工作区中无关的辅助目录。
fn require_no_descriptor(root: &File, name: &str) -> io::Result<()> {
    let dir = files::directory(root, name)?;
    let descriptor = files::optional(files::read_data(&dir, DESCRIPTOR, super::stage::descriptor_limit()))?;
    if descriptor.is_some() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("开发资源 Game/{name} 缺少游戏配置 sources.toml")));
    }
    Ok(())
}

// 持久化相对地址及展示用修订值，移动数据根不需要重写记录。
const LIST: &str = "SELECT id, folder, name, config_version, catalog, icon, background, channels,
    default_channel, default_quality, revision FROM game_resources ORDER BY id";

/// 活动游戏已在启动或发布时登记；状态窗口只读目录和配置版本，不再校验媒体。
/// 这些版本只用于比较；安装入口仍需复核每个已登记包的交付证据。
pub(in crate::server::resource_updater) fn versions(db: &mut Database) -> io::Result<BTreeMap<String, GameVersion>> {
    let conn = db.connection().map_err(io::Error::other)?;
    let sql = "SELECT folder, config_version FROM game_resources";
    let mut statement = conn.prepare(sql).map_err(io::Error::other)?;
    let version = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?));
    statement.query_map([], version).map_err(io::Error::other)?.collect::<rusqlite::Result<_>>().map_err(io::Error::other)
}

/// 只有数据库中的注册才对渲染端可见；不接受页面提供的图片文件名。
pub(super) fn list(db: &mut Database) -> io::Result<Vec<Game>> {
    let conn = db.connection().map_err(io::Error::other)?;
    let mut statement = conn.prepare(LIST).map_err(io::Error::other)?;
    let games = statement.query_map([], row).map_err(io::Error::other)?;
    games.collect::<rusqlite::Result<_>>().map_err(io::Error::other)
}

pub(super) type InstallEntry = (String, String, GameVersion, String);

/// 单个安装任务按稳定 ID 查询，不枚举其余游戏的配置和渠道。
pub(super) fn install_entry(conn: &rusqlite::Connection, id: &str) -> io::Result<Option<InstallEntry>> {
    use rusqlite::OptionalExtension;
    conn.query_row("SELECT folder, catalog, config_version, revision FROM game_resources WHERE id=?1", [id], |r| r.try_into())
        .optional()
        .map_err(io::Error::other)
}

// SQLite 中的渠道列表按 JSON 编码，读取时还原为字符串数组。
fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Game> {
    let raw = row.get::<_, String>(7)?;
    let channels =
        serde_json::from_str(&raw).map_err(|e| rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(e)))?;
    Ok(Game {
        id: row.get::<_, String>(0)?,
        folder: row.get::<_, String>(1)?,
        name: row.get::<_, String>(2)?,
        version: row.get::<_, GameVersion>(3)?,
        catalog: row.get::<_, String>(4)?,
        icon: row.get::<_, String>(5)?,
        background: row.get::<_, String>(6)?,
        channels,
        default_channel: row.get::<_, String>(8)?,
        default_quality: row.get::<_, String>(9)?,
        revision: row.get::<_, String>(10)?,
    })
}

const UPSERT: &str = "INSERT INTO game_resources
    (id,folder,name,config_version,catalog,icon,background,channels,default_channel,default_quality,revision)
    VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
    ON CONFLICT(id) DO UPDATE SET folder=excluded.folder,name=excluded.name,
      config_version=excluded.config_version,catalog=excluded.catalog,icon=excluded.icon,
      background=excluded.background,channels=excluded.channels,default_channel=excluded.default_channel,
      default_quality=excluded.default_quality,revision=excluded.revision";

fn upsert(statement: &mut Statement<'_>, game: &Game) -> rusqlite::Result<()> {
    let channels = serde_json::to_string(&game.channels).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let updated = statement.execute(params![
        game.id,
        game.folder,
        game.name,
        game.version,
        game.catalog,
        game.icon,
        game.background,
        channels,
        game.default_channel,
        game.default_quality,
        game.revision
    ]);
    updated.map(drop)
}

pub(super) fn register(db: &mut Database, game: &Game) -> io::Result<()> {
    // 先准备同一事务的语句，失败不会留下半个游戏登记。
    db.write_transaction(|tx| {
        let mut statement = tx.prepare(UPSERT)?;
        Ok(upsert(&mut statement, game)?)
    })
    .map_err(io::Error::other)
}

// 未变化的全树不启动 SQLite 写事务，启动时重复扫描也不改动已登记状态。
// 其余情形一次事务替换整份派生登记，对读者不存在半批文件记录。
pub(super) fn reconcile(db: &mut Database, games: &[Game]) -> io::Result<()> {
    if list(db)? == games {
        return Ok(());
    }
    // 刷新只涉及资源登记表。重复 ID 或写入失败会回滚整批，不污染安装记录。
    db.write_transaction(|tx| {
        tx.execute_batch("DELETE FROM game_resources")?;
        // 这张表只保存可重建的资源元数据，不包含游戏安装或用户选择。
        let mut insert = tx.prepare(UPSERT)?;
        for g in games {
            upsert(&mut insert, g)?;
        }
        Ok(())
    })
    .map_err(io::Error::other)
}
