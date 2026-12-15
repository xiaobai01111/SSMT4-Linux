//! 单个请求固定一个操作；目录导入只接受已选根与根内入口，不接受宿主目标路径。

mod game;
pub(super) mod window;

use super::{
    jobs::{Center, Control, DownloadJob, Page, RemoteMod},
    kind::Kind,
};
use crate::server::game_install::{installer, manifest, service};
use crate::server::migoto::remote_mods::Provider;
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use std::io;

// 活动与历史使用相反游标方向，不允许请求自行指定排序表达式。
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Active,
    History,
}

// 参数按操作反序列化；例如给 get 附加 releaseId 是协议错误，不会被悄悄忽略。
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
enum Request {
    Enqueue {
        kind: String,
        release_id: String,
    },
    #[serde(alias = "enqueueMigoto")]
    EnqueueLoaderRelease {
        source: String,
        version: String,
    },
    // 安装代次使用字符串；附件 ID 则来自站点，仍按 JSON 数字接收。
    // 授权只交给执行器，不属于下载快照。
    EnqueueRemoteMod {
        game: String,
        task: Id,
        workspace: crate::server::migoto::local_mods::ModWorkspace,
        provider: Provider,
        item: i64,
        file: i64,
        name: String,
        grant: Option<String>,
    },
    GameStatus {
        game_id: String,
    },
    BindGameDirectory {
        game_id: String,
        root: String,
        #[serde(deserialize_with = "choice")]
        channel: String,
        entry: String,
    },
    ForgetGameDirectory(Installation),
    // 检查只收画质；渠道、资源版本与源目录都从宿主登记重新读取。
    CheckGameDirectoryUpdate {
        game_id: String,
        job_id: Id,
        #[serde(deserialize_with = "choice")]
        quality: String,
    },
    ApplyGameDirectoryUpdate {
        game_id: String,
        job_id: Id,
        #[serde(deserialize_with = "update_token")]
        token: String,
    },
    // 每页上限由宿主固定，避免请求或回执过大耗尽控制通道。
    GameDirectoryUpdateFiles {
        game_id: String,
        job_id: Id,
        #[serde(deserialize_with = "update_token")]
        token: String,
        offset: u32,
    },
    RepairPreview(Installation),
    RepairApply(RepairTarget),
    RepairCancel(RepairTarget),
    RepairFiles {
        game_id: String,
        job_id: Id,
        #[serde(deserialize_with = "update_token")]
        token: String,
        offset: u32,
    },
    // 预览所绑定的资源修订仅用于后续应用；还原由安装代次定位本地日志。
    PreviewRules(Installation),
    ApplyRules {
        game_id: String,
        job_id: Id,
        #[serde(deserialize_with = "runtime_key")]
        revision: String,
    },
    RestoreRules(Installation),
    VerifyGame(Installation),
    // 运行号只定位这一轮校验，不能读取其他安装代次的结果。
    GameVerificationStatus {
        game_id: String,
        job_id: Id,
        run_id: Id,
    },
    UninstallGame(Installation),
    EnqueueGame {
        game_id: String,
        #[serde(deserialize_with = "choice")]
        channel: String,
        #[serde(deserialize_with = "choice")]
        quality: String,
    },
    EnqueueLauncherInstaller(Installation),
    InstallerDetails(JobTarget),
    ConfirmInstaller {
        job_id: Id,
        #[serde(deserialize_with = "runtime_key")]
        runtime_key: String,
    },
    ClearHistory {},
    List {
        scope: Scope,
        #[serde(default, deserialize_with = "cursor")]
        cursor: Option<Id>,
    },
    Get(JobTarget),
    Pause(JobTarget),
    Resume(JobTarget),
    Cancel(JobTarget),
}

// 所有维护命令共享游戏与安装代次的身份；
// 远程请求不能自行构造本机路径。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Installation {
    game_id: String,
    job_id: Id,
}

impl Installation {
    fn maintain(self, center: &Center<'_>, action: service::Action, revision: String) -> io::Result<Value> {
        center.games.maintain((&self.game_id, self.job_id.0), action, revision).map(Value::Maintenance)
    }
}

// 任务操作只接收公共任务号，拒绝路径或其他附加字段。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct JobTarget {
    job_id: Id,
}

// 业务 ID 仅在协议入口解析一次，内部始终使用 SQLite 主键。
struct Id(i64);
impl<'de> Deserialize<'de> for Id {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // JS number 不能无损表示 i64；同时拒绝前导零、正号和空白。
        let s = <&str>::deserialize(d)?;
        if !canonical(s) {
            return Err(D::Error::custom("任务标识不是规范的正十进制字符串"));
        }
        let id = s.parse().map_err(D::Error::custom)?;
        Ok(Id(id))
    }
}

// 先检查规范拼写，再由 i64 的解析器拒绝溢出；两步缺一不可。
fn canonical(s: &str) -> bool {
    matches!(s.as_bytes().first(), Some(b'1'..=b'9')) && s.bytes().all(|b| b.is_ascii_digit())
}

fn cursor<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Id>, D::Error> {
    // 只有缺省代表第一页，显式 null 和无效字符串均不接受。
    Id::deserialize(d).map(Some)
}

// 这两个标签只是冻结清单中的选项；
// 即使客户端跳过 Electron 也不得提交任意长参数。
fn choice<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    checked_string(d, manifest::valid_choice, "发布选项无效")
}
// 不把绝对路径或命令交给运行时扫描器。
// 此处只验证键的形状，归属还需宿主重查。

fn runtime_key<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    checked_string(d, |value| manifest::hex(value, 64), "本地 Proton 标识无效")
}

fn update_token<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    // 只收工人生成的固定长度令牌，不能把输出槽或文件名交给客户端选取。
    checked_string(d, |value| manifest::hex(value, 32), "外部游戏更新令牌无效")
}

// 应用与取消认同一修复计划；不接受客户端重新声明的缺失文件。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RepairTarget {
    game_id: String,
    job_id: Id,
    #[serde(deserialize_with = "update_token")]
    token: String,
}

// 固定选项统一在反序列化时拒绝，业务层不用再接收临时字符串。
fn checked_string<'de, D: Deserializer<'de>>(d: D, valid: impl FnOnce(&str) -> bool, error: &'static str) -> Result<String, D::Error> {
    let value = String::deserialize(d)?;
    valid(&value).then_some(value).ok_or_else(|| D::Error::custom(error))
}

// 外层回执已有 value 字段，内部沿用快照或分页对象，不另加枚举标签。
// 对端根据请求读取约定的快照类型，内部的堆分配不会改变线上字段。
#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum Value {
    Cache(serde_json::Value),
    Cleared(()),
    DirectoryChanged { ok: bool },
    DirectoryUpdateFiles(service::FilePage),
    Job(Box<DownloadJob>),
    Page(Page),
    Status(Box<service::GameStatus>),
    Installer(installer::Details),
    Maintenance(service::Maintenance),
    Rules(serde_json::Value),
}

impl Value {
    // 大快照装箱后不会撑大其他回执，序列化仍返回任务对象。
    fn job(row: DownloadJob) -> Self {
        Self::Job(Box::new(row))
    }
}

// 同一下载协议的旧客户端使用持久类别，窗口使用资源声明的公共标识。
#[derive(Clone, Copy)]
pub(super) enum Client {
    Cli,
    Window,
}

impl Client {
    fn component(self, kind: &str) -> io::Result<Kind> {
        match self {
            Self::Window => super::version_library::storage_for(kind, super::Action::Install),
            Self::Cli => {
                let kind = Kind::resolve(kind)?;
                kind.require(super::Action::Install)?;
                Ok(kind)
            }
        }
    }
}

// 历史清空和任务分页只影响账本。组件入队先将本次标识解析到持久类别。
pub(super) fn dispatch(center: &Center<'_>, line: &[u8], client: Client) -> io::Result<Value> {
    match serde_json::from_slice(line)? {
        Request::Enqueue { kind, release_id } => center.enqueue(client.component(&kind)?, &release_id).map(Value::job),
        Request::GameStatus { game_id } => center.game_status(&game_id).map(Box::new).map(Value::Status),
        Request::InstallerDetails(target) => center.installer_details(target.job_id.0).map(Value::Installer),
        Request::Get(target) => center.lookup(target.job_id.0).map(Value::job),
        request => ledger_request(center, request),
    }
}

// 全局任务分页与清空历史都不更新安装数据，由同一下载账本处理。
fn ledger_request(center: &Center<'_>, request: Request) -> io::Result<Value> {
    match request {
        Request::List { scope, cursor } => page(center, scope, cursor),
        Request::ClearHistory {} => center.clear_history().map(Value::Cleared),
        command => game::dispatch(center, command),
    }
}

// 旧窗口看见的任务号不是下一次安装的授权；宿主在排队前匹配两重身份。
fn change(center: &Center<'_>, command: Request) -> io::Result<Value> {
    use service::Action;
    let (installation, action, revision) = match command {
        Request::ApplyRules { game_id, job_id, revision } => (Installation { game_id, job_id }, Action::Apply, revision),
        Request::RestoreRules(i) => (i, Action::Restore, String::new()),
        Request::VerifyGame(i) => (i, Action::Verify, String::new()),
        Request::UninstallGame(i) => (i, Action::Uninstall, String::new()),
        queue => return change_queue(center, queue).map(Value::job),
    };
    installation.maintain(center, action, revision)
}

// 队列控制与启动向导各有自己的阶段屏障，均只返回宿主实际快照。
fn change_queue(center: &Center<'_>, request: Request) -> io::Result<DownloadJob> {
    match request {
        Request::EnqueueLoaderRelease { source, version } => center.enqueue_migoto(&source, &version),
        Request::EnqueueRemoteMod { game, task, workspace, provider, item, file, name, grant } => {
            center.enqueue_remote_mod(RemoteMod { game, task: task.0, workspace, provider, item, file, name }, grant)
        }
        Request::ConfirmInstaller { job_id, runtime_key } => center.confirm_installer(job_id.0, &runtime_key),
        control => apply_control(center, control),
    }
}

// 三条控制命令都先解析任务号，再由宿主选择对应执行槽。
fn apply_control(center: &Center<'_>, request: Request) -> io::Result<DownloadJob> {
    let (id, command) = match request {
        Request::Pause(target) => (target, Control::Pause),
        Request::Resume(target) => (target, Control::Resume),
        Request::Cancel(target) => (target, Control::Cancel),
        _ => {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "只读下载命令不可执行写操作"));
        }
    };
    center.control(id.job_id.0, command)
}

fn page(center: &Center<'_>, scope: Scope, cursor: Option<Id>) -> io::Result<Value> {
    center.list(matches!(scope, Scope::History), cursor.map(|c| c.0)).map(Value::Page)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reject(invalid: &str) {
        assert!(serde_json::from_str::<Request>(invalid).is_err(), "{invalid}");
    }

    #[test]
    fn launcher_installer_request_accepts_only_game_and_installation_identity() {
        let op = r#"{"op":"enqueueLauncherInstaller","gameId":"fixture","jobId":"9007199254740993""#;
        let valid = format!("{op}}}");
        let Request::EnqueueLauncherInstaller(request) = serde_json::from_str(&valid).unwrap() else {
            panic!("启动器下载应使用游戏安装身份");
        };
        assert_eq!((request.game_id.as_str(), request.job_id.0), ("fixture", 9_007_199_254_740_993));
        for extra in ["url", "filename", "sha256", "destinationPath", "channel"] {
            reject(&format!(r#"{op},"{extra}":"invalid"}}"#));
        }
    }

    #[test]
    fn import_request_cannot_supply_managed_paths_or_numeric_generation() {
        let bind = r#"{"op":"bindGameDirectory","gameId":"fixture","root":"/资料盘/游戏 A","channel":"","entry":""}"#;
        let Request::BindGameDirectory { root, channel, entry, .. } = serde_json::from_str(bind).unwrap() else {
            panic!("应允许目录优先导入");
        };
        assert_eq!((root.as_str(), channel.as_str(), entry.as_str()), ("/资料盘/游戏 A", "", ""));
        let forget = r#"{"op":"forgetGameDirectory","gameId":"fixture","jobId":"9007199254740993"}"#;
        let Request::ForgetGameDirectory(installation) = serde_json::from_str(forget).unwrap() else {
            panic!("解除关联必须使用登记代次");
        };
        assert_eq!(installation.job_id.0, 9_007_199_254_740_993);
        for invalid in [
            bind.replace(r#","channel":"""#, ""),
            bind.replace('}', r#","prefix":"/outside"}"#),
            forget.replace(r#""9007199254740993""#, "9007199254740993"),
            forget.replace('}', r#","root":"/outside"}"#),
        ] {
            reject(&invalid);
        }
    }

    #[test]
    fn update_requests_accept_identity_without_client_target_inputs() {
        let check = r#"{"op":"checkGameDirectoryUpdate","gameId":"fixture","jobId":"9007199254740993","quality":"高清"}"#;
        let Request::CheckGameDirectoryUpdate { job_id, quality, .. } = serde_json::from_str(check).unwrap() else {
            panic!("检查须接受无损代次和发布画质");
        };
        assert_eq!((job_id.0, quality.as_str()), (9_007_199_254_740_993, "高清"));
        let page =
            r#"{"op":"gameDirectoryUpdateFiles","gameId":"fixture","jobId":"1","token":"1234567890abcdef1234567890abcdef","offset":100}"#;
        let Request::GameDirectoryUpdateFiles { offset, .. } = serde_json::from_str(page).unwrap() else {
            panic!("分页必须接受零基偏移量");
        };
        assert_eq!(offset, 100);
        for invalid in [
            check.replace('}', r#","channel":"other"}"#),
            check.replace('}', r#","version":"3.0"}"#),
            page.replace("1234567890abcdef1234567890abcdef", "../../game.exe"),
            page.replace("100}", "-1}"),
        ] {
            // 桌面预加载之外的直接 socket 客户端也不能附加路径或扩大页大小。
            reject(&invalid);
        }
    }
}
