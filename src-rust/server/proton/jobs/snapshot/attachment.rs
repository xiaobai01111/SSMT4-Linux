//! 活动任务在同一行冻结游戏、安装代次、工作区和附件。旧历史只有复合键。
use super::{Subject, decimal};
use crate::server::{
    game_install::manifest::valid_id,
    migoto::{local_mods::ModWorkspace, remote_mods::Provider},
    proton::jobs::{RemoteMod, remote_mod::valid_attachment},
};
use serde::Serialize;

#[derive(Serialize)]
pub(in super::super) struct Attachment {
    game: String,
    #[serde(serialize_with = "decimal")]
    task: i64,
    workspace: ModWorkspace,
    provider: Provider,
    item: i64,
    file: i64,
}

impl Subject {
    // 直接移动入队时的原始字段。名称和许可均不能参与目标匹配。
    pub(in super::super) fn remote(request: RemoteMod) -> (Self, String) {
        let release = request.release_id();
        let RemoteMod { game, task, workspace, provider, item, file, name } = request;
        let attachment = Attachment { game, task, workspace, provider, item, file };
        (Self::RemoteMod(release, Some(Box::new(attachment))), name)
    }

    // V6 之前缺少工作区，保留原历史但不能用它定位或刷新本地目录。
    pub(in super::super) fn remote_history(release: String) -> Self {
        let target = Attachment::historical(&release);
        Self::RemoteMod(release, target.map(Box::new))
    }
}

impl Attachment {
    // 仅接受完整、无歧义的六段标识。方向与 settle_remote 的 SQL 一致。
    fn historical(release: &str) -> Option<Self> {
        let mut parts = release.split(':');
        let game = parts.next()?.to_owned();
        let task = number(parts.next()?)?;
        let workspace = ModWorkspace::from_key(parts.next()?)?;
        let provider = Provider::try_from(parts.next()?.to_owned()).ok()?;
        let item = number(parts.next()?).filter(|id| valid_attachment(*id))?;
        let file = number(parts.next()?).filter(|id| valid_attachment(*id))?;
        (valid_id(&game) && parts.next().is_none()).then_some(Self { game, task, workspace, provider, item, file })
    }
}

// 非规范拼写与溢出不得被归到另一份安装或附件。
fn number(value: &str) -> Option<i64> {
    let parsed = value.parse::<i64>().ok()?;
    (parsed > 0 && parsed.to_string() == value).then_some(parsed)
}
