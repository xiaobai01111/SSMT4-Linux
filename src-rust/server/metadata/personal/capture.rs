//! 只读采集与坏库的现场迁出共用逻辑验证，但只有后者保留原有凭据。

use super::{
    Item, Snapshot, credentials, projection,
    rows::{Kind, Saved, enabled},
};
use crate::server::{config::Config, database, game_launch::profile, migoto::Options, resource_updater::game};
use rusqlite::{Connection, Statement};
use serde_json::Value;
use std::{borrow::Cow, collections::BTreeMap, fs::File, io};

fn record(snapshot: &mut Snapshot, (kind, key): (Kind, String), projection: io::Result<(Value, u8)>) {
    let kind = kind.name();
    let Ok((value, roles)) = projection else {
        snapshot.issues.push((kind.into(), key, "个人数据无效，不能接受或导入".into()));
        return;
    };
    // 凭据原值不进入保护范围，报告只列出被排除的角色。
    let roles = credentials::ROLES.into_iter().filter(|(flag, _)| roles & flag != 0);
    snapshot.issues.extend(
        roles.map(|(_, role)| ("credential".into(), format!("{kind}/{key}/{role}"), "dataRecovery.reason.credentialExcluded".into())),
    );
    snapshot.items.push(Item { kind: kind.into(), key, value });
}

// 资源缓存只在生产登记有效；开发目录读错时仍可承认已安装和已导入的游戏。
const REGISTRATION_QUERY: &str = "SELECT EXISTS(SELECT 1 FROM game_installations WHERE game_id=?1
    UNION ALL SELECT 1 FROM game_directory_imports WHERE game_id=?1
    UNION ALL SELECT 1 FROM game_resources WHERE ?2 AND id=?1)";

struct Registrations<'a> {
    query: Option<Statement<'a>>,
    worktree: io::Result<Option<BTreeMap<String, String>>>,
}

impl<'a> Registrations<'a> {
    fn load(db: &'a Connection) -> Self {
        // 登记查询并非档案正文的验证条件；准备失败只令这一轮无数据库登记佐证。
        let query = db.prepare(REGISTRATION_QUERY).ok();
        Self { query, worktree: game::worktree_names() }
    }

    fn contains(&mut self, key: &str) -> bool {
        self.worktree.as_ref().ok().and_then(Option::as_ref).is_some_and(|names| names.contains_key(key))
            || self.query.as_mut().is_some_and(|query| {
                query.query_row((key, matches!(self.worktree, Ok(None))), database::first_column::<bool>).unwrap_or(false)
            })
    }
}

fn capture_table(db: &Connection, snapshot: &mut Snapshot, (kind, check_registration): (Kind, bool)) -> io::Result<()> {
    let mut registrations = None;
    // 单行载荷读取失败仍保留这一行的诊断，扫描继续处理其他键。
    kind.each_row(db, |key, text| {
        let projection = text.and_then(|text| observed(snapshot, (kind, &key), text));
        // 只为有效的游戏档案查登记，坏库尽量读取时不需要此额外证据。
        if check_registration && matches!(kind, Kind::Profile) && projection.is_ok() && registered(&mut registrations, db, &key) {
            snapshot.profile_registrations.insert(key.clone());
        }
        record(snapshot, (kind, key), projection);
        Ok(())
    })
}

fn registered<'a>(cache: &mut Option<Registrations<'a>>, db: &'a Connection, key: &str) -> bool {
    cache.get_or_insert_with(|| Registrations::load(db)).contains(key)
}

fn observed(snapshot: &mut Snapshot, (kind, key): (Kind, &str), text: &str) -> io::Result<(Value, u8)> {
    let projection = projection::project(kind, key, text);
    if matches!(kind, Kind::Profile) || projection.is_err() {
        // 同一行的原字节绑定未公开字段；只有摘要能离开业务事务。
        snapshot.witnesses.insert((kind.name().into(), key.into()), super::super::objects::digest(text.as_bytes()));
    }
    projection
}

pub(in crate::server::metadata) fn capture_db(config: &File, db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    for kind in Kind::ALL {
        capture_table(db, snapshot, (kind, true))?;
    }
    capture_legacy(config, Some(db), snapshot)
}

fn readable_kinds(db: &Connection, version: usize) -> impl Iterator<Item = Kind> + '_ {
    // 只尝试已知发布结构，不能猜测外部重建表的列名或类型。
    // 没有可证明的迁移前缀时不解释任何业务列，由数据库诊断报告缺失范围。
    Kind::ALL.into_iter().filter(move |kind| matches!(database::known_table(db, version, kind.name()), Ok(true)))
}

pub(in crate::server::metadata) fn capture_readable(db: &Connection, snapshot: &mut Snapshot) {
    let Ok(version) = database::verify_history(db) else {
        return;
    };
    for kind in readable_kinds(db, version) {
        // 全库问题仍另行报告；单表坏页不能遮挡其他表中可读的项目。
        if capture_table(db, snapshot, (kind, false)).is_err() {
            snapshot.issues.push((kind.name().into(), "*".into(), "此表无法完整读取，未核验的行仍留在原库".into()));
        }
    }
}

pub(in crate::server::metadata) fn keep_readable(source: &Connection, target: &Connection) -> io::Result<()> {
    // 未知迁移历史只能留在隔离原库，不能将未经验证的表复制到新库。
    let Ok(version) = database::verify_history(source) else {
        return Ok(());
    };
    for kind in readable_kinds(source, version) {
        carry_table((source, target), kind)?;
    }
    Ok(())
}

fn carry_table((source, target): (&Connection, &Connection), kind: Kind) -> io::Result<()> {
    let mut written = Ok(());
    // 源坏页已在预览中报告；目标写入失败须中止，而不能悄悄漏掉可读数据。
    let _read = kind.each_row(source, |key, text| {
        written = carry(target, kind, (&key, text));
        written.as_ref().map(|_| ()).map_err(|_| io::ErrorKind::Interrupted.into())
    });
    written
}

fn carry(target: &Connection, kind: Kind, (key, text): (&str, io::Result<&str>)) -> io::Result<()> {
    let Ok(text) = text else {
        return Ok(());
    };
    let Ok(verified) = verify_current(kind, text) else {
        return Ok(());
    };
    // 暂存的是活动库，不是恢复内容；保留可读的未选值及原有凭据。
    kind.row(key)?.write_current(target, verified)
}

fn verify_current(kind: Kind, text: &str) -> io::Result<Saved<'_>> {
    // 只验证业务输入，不构建不会写入恢复库的公开投影。
    match kind {
        Kind::Proton => return Ok(Saved::Registration),
        Kind::Global => return enabled(text).map(Saved::Enabled),
        Kind::Profile => {
            profile::recovery_parse(text)?;
        }
        Kind::Importer => {
            Options::recovery_parse(text)?;
        }
    }
    Ok(Saved::Settings(Cow::Borrowed(text)))
}

pub(in crate::server::metadata) fn capture_legacy(config: &File, db: Option<&Connection>, snapshot: &mut Snapshot) -> io::Result<()> {
    let kind = Kind::Profile;
    for (key, text) in Config::recovery_legacy_profiles(config)? {
        let Ok(row) = kind.row(&key) else {
            continue;
        };
        // 新库的记录存在即优先，不能用旧配置覆盖无法解析的新记录。
        let current = db.map(|db| row.with_text(db, |_| ())).transpose()?.flatten();
        if current.is_none() {
            let value = projection::project_profile(&key, &text);
            record(snapshot, (kind, key), value);
        }
    }
    Ok(())
}
