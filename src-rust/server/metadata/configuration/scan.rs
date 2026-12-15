//! 启停扫描不创建配置、不运行业务迁移，也不把可选备份当作活动值。

use super::{
    GAME, HOME, Item, identity,
    observation::{Live, read_fields},
    try_read_lock, value,
};
use crate::server::{
    config::{Scope, Settings, game, remote_token},
    filesystem::{descriptor, open_existing},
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
        read_fields(directory, OsStr::new(self.name), self.scope)
    }
}

// 两类子项都只取受信目录下的文件名，不跟随目标。
fn names(root: &File) -> io::Result<impl Iterator<Item = io::Result<std::ffi::OsString>>> {
    Ok(fs::read_dir(descriptor(root))?.map(|entry| entry.map(|file| file.file_name())))
}

fn each_game(root: &File, mut visit: impl FnMut(&File, ConfigFile<'_>) -> io::Result<()>) -> io::Result<()> {
    let Some(games) = optional_directory(game::open_directory(root))? else { return Ok(()) };
    // 目录描述符固定为 games；只取文件名，不沿目录项递归或跟随目录链接。
    for name in names(&games)? {
        let name = name?;
        let Some(file) = name.to_str().and_then(ConfigFile::game) else { continue };
        visit(&games, file)?;
    }
    Ok(())
}

// 损坏的旧游戏文档由配置扫描单独报告，不给数据库提供不可信的 profile_json。
fn legacy_profile(dir: &File, file: &ConfigFile<'_>) -> io::Result<Option<(String, String)>> {
    let (Scope::Game(id), false) = (file.scope, file.backup) else { return Ok(None) };
    let profile = match file.settings(dir) {
        Ok(fields) => fields.and_then(|mut fields| fields.remove("profile_json")),
        Err(error) if error.kind() != io::ErrorKind::InvalidData => return Err(error),
        // 旧文档的解析问题由活动文件观察报告，不影响其他可迁移档案。
        Err(_) => None,
    };
    Ok(profile.map(|profile| (id.into(), profile)))
}

// 旧档案只作为资料库迁移输入，不被普通配置恢复重放。
pub(in crate::server) fn legacy_profiles(root: &File) -> io::Result<Vec<(String, String)>> {
    let mut profiles = Vec::new();
    each_game(root, |dir, file| {
        profiles.extend(legacy_profile(dir, &file)?);
        Ok(())
    })?;
    Ok(profiles)
}

// 备份仅提供同一业务键的额外候选，不参与可信头与现场的比较。
fn observe(file: ConfigFile<'_>, directory: &File, snapshot: &mut Snapshot) {
    if file.backup {
        observe_backup(file, directory, snapshot);
        return;
    }
    let (kind, key) = identity(file.scope);
    let live = match Live::observe(directory, OsStr::new(file.name), file.scope) {
        Ok(Some(live)) => live,
        Ok(None) => return,
        Err(error) => return report_file(snapshot, (kind, key), error),
    };
    if file.scope == Scope::Global && live.is_corrupted() {
        // 原备份不合格时，只省略整文件候选，不影响原件诊断。
        snapshot.full_global_backup = super::full_backup::Candidate::inspect(directory, &live).ok().flatten();
    }
    record_live(snapshot, (kind, key), live);
}

fn observe_backup(file: ConfigFile<'_>, directory: &File, snapshot: &mut Snapshot) {
    // 可选备份读错不阻断活动值判定；只有读到归属匹配的投影才展示候选。
    let projection = file.settings(directory).ok().flatten().and_then(|fields| value(file.scope, &fields));
    let (kind, key) = identity(file.scope);
    snapshot.backups.extend(projection.map(|value| Item { kind: kind.into(), key: key.into(), value }));
}

fn record_live(snapshot: &mut Snapshot, (kind, key): (&str, &str), live: Live) {
    // 畸形且归属明确的原件也有见证；普通读错仍不能授权覆盖。
    if live.fields.is_ok() || live.is_corrupted() {
        snapshot.witnesses.insert((kind.into(), key.into()), live.witness);
    }
    match live.fields {
        Ok(_) => snapshot.items.extend(live.projection.map(|value| Item { kind: kind.into(), key: key.into(), value })),
        Err(error) => report_file(snapshot, (kind, key), error),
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
        Ok(_) => snapshot.issues.push(("credential".into(), role.into(), "dataRecovery.reason.credentialExcluded".into())),
        Err(rustix::io::Errno::NOENT) => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

pub(in crate::server::metadata) fn capture(_: &Path, config: &Path, snapshot: &mut Snapshot) -> io::Result<()> {
    let Some(root) = open_root(config)? else { return Ok(()) };
    observe(ConfigFile { scope: Scope::Global, name: "global.conf", backup: false }, &root, snapshot);
    observe(ConfigFile { scope: Scope::Global, name: "global.bak", backup: true }, &root, snapshot);
    capture_games(&root, snapshot);
    capture_credential(&root, snapshot, ("github.token", "GitHub token"))?;
    for file in names(&root)? {
        let file = file?;
        if let Some(name) = file.to_str().filter(|name| remote_token::file_key(name).is_some()) {
            capture_credential(&root, snapshot, (name, name))?;
        }
    }
    Ok(())
}

fn report_file(snapshot: &mut Snapshot, (kind, key): (&str, &str), error: io::Error) {
    let role = if kind == HOME { "global.conf" } else { "games/*.conf" };
    snapshot.issues.push((kind.into(), key.into(), format!("{role}: {}", diagnostic(error))));
}

fn diagnostic(error: io::Error) -> String {
    // 解析异常可能带出原值，只报告类型与文件角色。
    if error.kind() == io::ErrorKind::InvalidData && error.to_string().starts_with("不支持的配置版本") {
        return "配置格式版本不受支持".into();
    }
    format!("配置校验失败（{}）", error.kind())
}
