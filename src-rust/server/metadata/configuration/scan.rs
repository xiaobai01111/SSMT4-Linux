//! 启停扫描不创建配置、不运行业务迁移，也不把可选备份当作活动值。

use super::{GAME, GLOBAL, Item, LOG, files::file_witness, identity, try_read_lock, value};
use crate::server::{
    config::{Scope, Settings, game, read_settings, storage},
    filesystem::{descriptor, open_existing},
    logging::storage_policy::{self, StoragePolicy},
    metadata::Snapshot,
};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    path::Path,
};

// 只有 ENOENT 代表可选文件不存在；重定向、权限异常和损坏保持失败状态。
fn optional_directory(result: io::Result<File>) -> io::Result<Option<File>> {
    match result {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 缺失配置根属于待比对的现场状态；锁争用和读错误直接交给会话报告。
fn open_root(config: &Path) -> io::Result<Option<File>> {
    let Some(root) = optional_directory(open_existing(config))? else { return Ok(None) };
    try_read_lock(&root)?;
    Ok(Some(root))
}

// 只检查正式命名的配置与同作用域备份；暂存文件不属于任何游戏。
struct ConfigFile<'a> {
    scope: Scope<'a>,
    name: &'a str,
    backup: bool,
}

impl<'a> ConfigFile<'a> {
    fn game(name: &'a str) -> Option<Self> {
        let (id, backup) = name.strip_suffix(".conf").map(|id| (id, false)).or_else(|| name.strip_suffix(".bak").map(|id| (id, true)))?;
        game::check_id(id).ok()?;
        Some(Self { scope: Scope::Game(id), name, backup })
    }

    // 与正常配置读取共用版本迁移及校验，不将迁移结果写回原件。
    fn settings(&self, directory: &File) -> io::Result<Option<Settings>> {
        let text = storage::read_optional(&descriptor(directory).join(self.name))?;
        text.map(|text| read_settings(self.scope, &text).map(|(fields, _)| fields)).transpose()
    }
}

fn each_game(root: &File, mut visit: impl FnMut(&File, ConfigFile<'_>) -> io::Result<()>) -> io::Result<()> {
    let Some(games) = optional_directory(game::open_directory(root))? else { return Ok(()) };
    // 目录描述符固定为 games；只取文件名，不沿目录项递归或跟随目录链接。
    for entry in fs::read_dir(descriptor(&games))? {
        let name = entry?.file_name();
        let Some(file) = name.to_str().and_then(ConfigFile::game) else { continue };
        visit(&games, file)?;
    }
    Ok(())
}

// 损坏的旧游戏文档由配置扫描单独报告，不给数据库提供不可信的 profile_json。
fn legacy_profile(dir: &File, file: &ConfigFile<'_>) -> io::Result<Option<(String, String)>> {
    let Scope::Game(id) = file.scope else { return Ok(None) };
    if file.backup {
        return Ok(None);
    }
    let profile = match file.settings(dir) {
        Ok(Some(mut fields)) => fields.remove("profile_json"),
        Ok(None) => None,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => None,
        Err(error) => return Err(error),
    };
    Ok(profile.map(|profile| (id.into(), profile)))
}

// 旧档案只作为资料库迁移输入，不被普通配置恢复重放。
pub(in crate::server) fn legacy_profiles(config: &Path) -> io::Result<Vec<(String, String)>> {
    let Some(root) = open_root(config)? else { return Ok(Vec::new()) };
    let mut profiles = Vec::new();
    each_game(&root, |dir, file| {
        profiles.extend(legacy_profile(dir, &file)?);
        Ok(())
    })?;
    Ok(profiles)
}

// 备份仅提供同一业务键的额外候选，不参与可信头与现场的比较。
fn observe(file: ConfigFile<'_>, directory: &File, snapshot: &mut Snapshot) {
    let (kind, key) = identity(file.scope);
    match file.settings(directory) {
        Ok(Some(fields)) => {
            let slot = if file.backup { &mut snapshot.backups } else { &mut snapshot.items };
            slot.push(Item { kind: kind.into(), key: key.into(), value: value(file.scope, &fields) });
        }
        Err(e) if !file.backup => {
            let witness = file_witness(directory, OsStr::new(file.name));
            report_file(snapshot, (kind, key), (e, witness));
        }
        // 可选备份未通过校验时不能用于还原，活动文件仍独立报告。
        Ok(None) | Err(_) => (),
    }
}

fn capture_games(root: &File, snapshot: &mut Snapshot) {
    let games = each_game(root, |dir, file| {
        observe(file, dir, snapshot);
        Ok(())
    });
    if let Err(e) = games {
        // 目录枚举失败可能隐藏多个游戏，通配诊断禁止把未知项判为删除。
        snapshot.issues.push((GAME.into(), "*".into(), diagnostic(e)));
    }
}

// 令牌只检查名字是否存在，连原文件内容都不读。
fn capture_credential(root: &File, snapshot: &mut Snapshot, (name, role): (&str, &str)) -> io::Result<()> {
    match rustix::fs::statat(root, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => snapshot.issues.push(("credential".into(), role.into(), "Excluded from recovery; configure separately if needed".into())),
        Err(rustix::io::Errno::NOENT) => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

// 日志保留策略不属于通用键值配置，按自己的读入口与序列化规则归档。
fn capture_policy(root: &File, snapshot: &mut Snapshot) {
    match StoragePolicy::read_at(root) {
        Ok(Some(policy)) => snapshot.items.push(Item { kind: LOG.into(), key: "policy".into(), value: policy.recovery_value() }),
        Ok(None) => (),
        Err(error) => {
            let witness = file_witness(root, OsStr::new(storage_policy::NAME));
            report_file(snapshot, (LOG, "policy"), (error, witness));
        }
    }
}

pub(in crate::server::metadata) fn capture(_: &Path, config: &Path, snapshot: &mut Snapshot) -> io::Result<()> {
    let Some(root) = open_root(config)? else { return Ok(()) };
    observe(ConfigFile { scope: Scope::Global, name: "global.conf", backup: false }, &root, snapshot);
    observe(ConfigFile { scope: Scope::Global, name: "global.bak", backup: true }, &root, snapshot);
    capture_games(&root, snapshot);
    capture_credential(&root, snapshot, ("github.token", "GitHub token"))?;
    capture_credential(&root, snapshot, ("nexus.token", "Nexus API key"))?;
    capture_policy(&root, snapshot);
    Ok(())
}

// 原始摘要仅用于确认现场未变化；普通配置值不会来自损坏字节。
type Failure = (io::Error, io::Result<Option<String>>);

fn report_file(snapshot: &mut Snapshot, (kind, key): (&str, &str), (error, witness): Failure) {
    if let Ok(Some(witness)) = witness {
        snapshot.witnesses.insert((kind.into(), key.into()), witness);
    }
    let role = match kind {
        GLOBAL => "global.conf",
        GAME => "games/*.conf",
        _ => "log-storage.json",
    };
    snapshot.issues.push((kind.into(), key.into(), format!("{role}: {}", diagnostic(error))));
}

fn diagnostic(error: io::Error) -> String {
    // 解析异常可能带出原值，只报告类型与文件角色。
    if error.kind() == io::ErrorKind::InvalidData && error.to_string().starts_with("不支持的配置版本") {
        return "配置格式版本不受支持".into();
    }
    format!("配置校验失败（{}）", error.kind())
}
