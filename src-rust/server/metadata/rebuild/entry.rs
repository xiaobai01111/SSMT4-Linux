//! 每个展示项都可以单独失效；缺少证据的项目不会给页面发放选择 ID。
use super::super::{
    business_db, directions, directory_imports, invalid,
    rebuild_receipt::{Item, Kind, Outcome},
    scan::Row,
};
use super::{
    Origin,
    evidence::{Evidence, PROFILE, Proof},
};
use crate::server::game_install::installed_metadata::recovery as game;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Status {
    Trusted,
    Original,
    #[default]
    Unavailable,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Entry {
    kind: String,
    key: String,
    status: Status,
    needs_configuration: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    game: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requires: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    runtime_refs: Vec<String>,
    // 选择只引用报告中的行；数据库结构步骤不向页面暴露 ID。
    #[serde(skip)]
    choice: Option<(usize, &'static str)>,
    #[serde(skip)]
    installation: Option<String>,
}

impl Entry {
    pub fn remaining(origin: &Origin) -> Self {
        // 通配项只供展示，不能借它恢复整个表或执行 SQL。
        let (status, reason) = if matches!(origin, Origin::Known | Origin::Reset) {
            (Status::Original, "原库中其余可读内容随原结构迁入；不会建立新的可信头")
        } else {
            (Status::Unavailable, "无法核验的行不重新登记；可信记录和仍存在的原件保留")
        };
        Self { kind: business_db::KIND.into(), key: "*".into(), status, reason: Some(reason.into()), ..Self::default() }
    }

    // 列表使用脱敏的显示键，执行时只按报告索引查原始值。
    pub fn new((index, row): (usize, &Row), origin: &Origin, evidence: &Evidence<'_>) -> Self {
        let (status, action) = origin.choice(row);
        let proof =
            if matches!(status, Status::Unavailable) { Ok(Proof::default()) } else { evidence.verify(row, action.unwrap_or_default()) };
        let mut entry = Self {
            kind: row.kind.clone(),
            key: row.key.clone(),
            status,
            needs_configuration: row.needs_configuration.clone(),
            id: action.filter(|action| *action != "rebuild").map(|_| row.id.clone()),
            reason: reason(status, row),
            game: game_key(row),
            choice: action.map(|action| (index, action)),
            ..Self::default()
        };
        entry.attach(proof);
        entry
    }

    fn attach(&mut self, proof: io::Result<Proof>) {
        // 任一缺件只撤销这一项的授权，不改变其他项或旧可信头。
        match proof {
            Ok(proof) => {
                self.installation = proof.installation;
                // 运行组件版本只展示，不变成登记安装的强制依赖。
                self.runtime_refs = proof.runtime_refs;
            }
            Err(error) => self.unavailable(directions::reason_text(&error)),
        }
    }

    fn unavailable(&mut self, reason: String) {
        self.status = Status::Unavailable;
        self.reason = Some(reason);
        // 同时撤销页面可见的 ID 和宿主内部的执行索引。
        (self.id, self.choice) = (None, None);
    }

    fn chosen(&self, selected: &BTreeSet<&str>) -> Option<(usize, &'static str)> {
        let (index, action) = self.choice?;
        // 展示专用项目没有执行索引，不能被当成可选恢复项。
        // 专用计划总有 schema 步骤；其他键必须显式出现在 ID 集合里。
        let included = self.id.as_deref().is_some_and(|id| selected.contains(id));
        (action == "rebuild" || included).then_some((index, action))
    }

    pub(super) fn omission(&self, number: usize, selected: &BTreeSet<&str>) -> io::Result<Option<Item>> {
        if self.chosen(selected).is_some() {
            return Ok(None);
        }
        let outcome = match (self.id.is_some(), self.status) {
            (true, _) => Outcome::NotSelected,
            (_, Status::Unavailable) => Outcome::Unavailable,
            _ => Outcome::NotVerified,
        };
        Ok(Some(Item { number, kind: Kind::from((&self.kind, &self.key))?, outcome }))
    }

    // 依赖必须出现在同一张确认清单里，不能只靠源库曾经存在安装来授权。
    pub fn selected<'a>(&self, rows: &'a [Row], ids: &BTreeSet<&str>) -> io::Result<Option<(&'a Row, &'static str)>> {
        let Some((index, action)) = self.chosen(ids) else { return Ok(None) };
        if self.requires.as_deref().is_some_and(|id| !ids.contains(id)) {
            return Err(invalid("外部目录关联必须同时选择同一任务的已核验安装"));
        }
        Ok(Some((&rows[index], action)))
    }

    fn bind_installation(&mut self, installs: &BTreeMap<&str, &str>, evidence: &Evidence<'_>) {
        let Some(key) = self.installation.take() else { return };
        // 已核验且会保留的同任务安装不需要额外选择。
        if evidence.has_original(game::KIND, &key) {
            return;
        }
        if let Some(id) = installs.get(key.as_str()) {
            self.requires = Some((*id).into());
            self.reason = Some("须同时选择同一任务的安装；运行环境仍需核验".into());
        } else {
            // 不把没有原安装的关联降格成独立导入。
            self.unavailable("无法核验同一任务的安装；保留原关联，不重新登记".into());
        }
    }
}

fn reason(status: Status, row: &Row) -> Option<String> {
    match status {
        // 损坏的是可信对象时优先展示该证据，而不是把它误判为原库不可达。
        Status::Unavailable => row.reason.clone().or_else(|| Some("没有可核验的恢复记录，保留原件和可信头".into())),
        _ if row.kind == game::KIND || row.kind == PROFILE => Some("可恢复登记；运行所需组件和环境仍需重新核验".into()),
        _ => None,
    }
}

fn game_key(row: &Row) -> Option<String> {
    // 安装键含任务号；分组用游戏 ID，依赖匹配仍要求精确的任务号。
    match row.kind.as_str() {
        game::KIND => row.key.split_once('/').map(|(game, _)| game.into()),
        PROFILE | directory_imports::KIND => Some(row.key.clone()),
        _ => None,
    }
}

pub(super) fn link_imports(entries: &mut [Entry], rows: &[Row], evidence: &Evidence<'_>) {
    // 只索引另一条确实可以登记的安装，不用外部路径猜测任务依赖。
    let installs = entries
        .iter()
        .filter(|entry| entry.kind == game::KIND)
        .filter_map(|entry| entry.choice.map(|(index, _)| (rows[index].key.as_str(), rows[index].id.as_str())))
        .collect();
    for entry in entries {
        entry.bind_installation(&installs, evidence);
    }
}
