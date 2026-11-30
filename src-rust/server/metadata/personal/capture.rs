//! 只读采集与坏库的现场迁出共用逻辑验证，但只有后者保留原有凭据。

use super::{
    Item, Snapshot, credentials, projection,
    rows::{Kind, Saved, enabled},
};
use crate::server::{config::Config, database, game_launch::profile, migoto::Options};
use rusqlite::Connection;
use serde_json::Value;
use std::{borrow::Cow, io, path::Path};

fn record(snapshot: &mut Snapshot, (kind, key): (Kind, String), projection: io::Result<(Value, u8)>) {
    let kind = kind.name();
    let Ok((value, roles)) = projection else {
        snapshot.issues.push((kind.into(), key, "个人数据无效，不能接受或导入".into()));
        return;
    };
    // 只汇报缺失的凭据角色，不让恢复报告携带原密码或参数。
    let roles = credentials::ROLES.into_iter().filter(|(flag, _)| roles & flag != 0);
    snapshot.issues.extend(roles.map(|(_, role)| ("credential".into(), format!("{kind}/{key}/{role}"), "恢复后需重新配置此类凭据".into())));
    snapshot.items.push(Item { kind: kind.into(), key, value });
}

fn capture_table(db: &Connection, snapshot: &mut Snapshot, kind: Kind) -> io::Result<()> {
    // 单行载荷读取失败仍保留这一行的诊断，扫描继续处理其他键。
    kind.each_row(db, |key, text| {
        let projection = match text {
            Ok(text) => observed(snapshot, (kind, &key), text),
            Err(error) => Err(error),
        };
        record(snapshot, (kind, key), projection);
        Ok(())
    })
}

fn observed(snapshot: &mut Snapshot, (kind, key): (Kind, &str), text: &str) -> io::Result<(Value, u8)> {
    let projection = projection::project(kind, key, text);
    if projection.is_err() {
        // 坏记录只能留下现场摘要，不能把解析失败的原文写入恢复库。
        snapshot.witnesses.insert((kind.name().into(), key.into()), super::super::objects::digest(text.as_bytes()));
    }
    projection
}

pub(in crate::server::metadata) fn capture_db(config: &Path, db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    for kind in Kind::ALL {
        capture_table(db, snapshot, kind)?;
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
        if capture_table(db, snapshot, kind).is_err() {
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
        kind.each_row(source, |key, text| carry(target, kind, (&key, text)))?;
    }
    Ok(())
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

pub(in crate::server::metadata) fn capture_legacy(config: &Path, db: Option<&Connection>, snapshot: &mut Snapshot) -> io::Result<()> {
    let kind = Kind::Profile;
    for (key, text) in Config::recovery_legacy_profiles(config)? {
        let Ok(row) = kind.row(&key) else {
            continue;
        };
        // 新库的记录存在即优先，不能用旧配置覆盖无法解析的新记录。
        let current = db.map(|db| row.with_text(db, |_| ())).transpose()?.flatten();
        if current.is_none() {
            record(snapshot, (kind, key), projection::project_profile(&text));
        }
    }
    Ok(())
}
