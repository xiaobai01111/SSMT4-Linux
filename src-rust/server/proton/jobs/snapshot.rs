//! 所有下载任务按同一个正十进制编号分页；
//! 资源类型只决定可提交的业务标识。

use super::{Kind, TaskId};
use serde::{Serialize, Serializer, ser::SerializeStruct};
use std::path::PathBuf;

pub(super) enum Subject {
    Component(Kind, String),
    Game(String),
    // 资源包有独立类型，不参与游戏或兼容层的安装控制。
    Migoto(String),
    RemoteMod(String),
    LauncherInstaller(String),
}

impl Serialize for Subject {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // 判别字段和唯一业务 ID 一起输出，避免 gameId 与 releaseId 可空组合。
        let mut record = serializer.serialize_struct("Subject", 2)?;
        let (kind, field, id) = match self {
            Self::Component(kind, id) => (kind.directory(), "releaseId", id),
            Self::Game(id) => ("game", "gameId", id),
            Self::Migoto(id) => ("migoto", "releaseId", id),
            Self::RemoteMod(id) => ("remoteMod", "releaseId", id),
            Self::LauncherInstaller(id) => ("launcherInstaller", "releaseId", id),
        };
        record.serialize_field("kind", kind)?;
        record.serialize_field(field, id)?;
        record.end()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DownloadJob {
    // JS number 不保证保留 i64。只在协议边界格式化；游标仍按整数比较。
    #[serde(serialize_with = "decimal")]
    pub(crate) job_id: i64,
    #[serde(flatten)]
    pub(super) subject: Subject,
    pub(crate) name: String,
    pub(crate) phase: String,
    pub(crate) received: u64,
    pub(crate) total: Option<u64>,
    pub(crate) bytes_per_second: u64,
    pub(crate) disk_write_bytes_per_second: Option<u64>,
    pub(crate) eta_seconds: Option<u64>,
    pub(crate) error: Option<String>,
    // 只有启动器安装包有由下载宿主固定的输出文件；组件和游戏继续使用原有回执。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) destination_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) install_progress: Option<crate::server::game_install::progress::InstallProgress>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) stage_history: Vec<crate::server::task_progress::Stage>,
    pub(crate) processed_entries: Option<u64>,
    // 单项仍可作为通知或安装回执；已清除的终态不能据此重新加入列表。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) history_cleared: bool,
    // 游戏没有单项的底层 TaskId；宿主根据整份清单汇总，不能暴露私有编号。
    #[serde(skip)]
    pub(super) task: Option<TaskId>,
}

// 任务号按十进制字符串传给渲染器，避免 JavaScript 数值丢失精度。
pub(super) fn decimal<S: Serializer>(id: &i64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(id)
}

impl DownloadJob {
    pub(super) fn new(identity: (i64, Subject), phase: String, display: (String, Option<u64>)) -> Self {
        let (job_id, subject) = identity;
        let (name, total) = display;
        Self {
            job_id,
            subject,
            phase,
            name,
            total,
            error: None,
            destination_path: None,
            task: None,
            history_cleared: false,
            stage_history: Vec::new(),
            received: 0,
            bytes_per_second: 0,
            disk_write_bytes_per_second: None,
            eta_seconds: None,
            processed_entries: None,
            install_progress: None,
        }
    }

    // 游戏和组件共用任务序列，游戏快照单独携带游戏标识。
    pub(crate) fn game(id: i64, game_id: String, display: String) -> Self {
        Self::new((id, Subject::Game(game_id)), "queued".into(), (display, None))
    }

    // 只有匹配的组件历史可以授权同一次组件结算；游戏的同名标识不是组件。
    pub(super) fn component(&self, kind: Kind, id: &str) -> bool {
        matches!(&self.subject, Subject::Component(k, release) if *k == kind && release == id)
    }

    pub(super) fn is_game(&self, game: &str) -> bool {
        matches!(&self.subject, Subject::Game(id) if id == game)
    }
}
