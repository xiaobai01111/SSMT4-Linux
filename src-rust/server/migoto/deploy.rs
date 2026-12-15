//! 桌面只能选择已下载的版本，不能指定部署目标或向执行器传入任意目录。

use super::{MigotoMode, Snapshot, deployment, dx11, dx12_deployment, importers, invalid, packages, snapshot};
use crate::server::migoto::Protocol;
use crate::server::{database, filesystem::UserDirs, game_install::guard, game_launch::runtime};
use rusqlite::TransactionBehavior;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

// 两个版本分属不同来源；回执与页面使用同一对字段。
#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Versions {
    pub library: String,
    pub importer: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    importer: String,
    task_id: String,
    mode: MigotoMode,
    #[serde(default, deserialize_with = "versions")]
    packages: Option<Versions>,
}

// 只有省略整个字段才表示撤销。位置数组和显式空值都不能代表具名版本对。
fn versions<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Option<Versions>, D::Error> {
    use serde::de::Error;
    let fields = serde_json::Map::deserialize(decoder)?;
    let versions: Versions = serde_json::from_value(fields.into()).map_err(Error::custom)?;
    // 空版本表示经设置保存的本地来源。其余标识复用附件的受控叶名协议。
    if [&versions.library, &versions.importer].iter().any(|tag| !tag.is_empty() && !packages::valid_tag(tag)) {
        return Err(Error::custom("3DMigoto 发行标签无效。"));
    }
    Ok(Some(versions))
}

enum Operation {
    Active(Request),
    Retired(deployment::Retired),
}

fn read_request(action: &str, input: impl Read) -> io::Result<Operation> {
    // 在查询活动配置和获取游戏锁之前拒绝超限或动作不匹配的请求。
    let mut bytes = Vec::new();
    input.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(invalid("3DMigoto 部署请求过长。"));
    }
    // serde 还允许按字段位置反序列化数组，部署入口只接收具名对象。
    if bytes.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
        return Err(invalid("请使用具名对象指定部署任务和模式。"));
    }
    // 过期任务没有有效导入器；它的请求类型不接受任何部署参数。
    if action == "undeploy-retired" {
        return Ok(Operation::Retired(serde_json::from_slice(&bytes)?));
    }
    let request: Request = serde_json::from_slice(&bytes)?;
    if !crate::server::game_install::manifest::valid_id(&request.importer) {
        return Err(invalid("3DMigoto 导入器标识无效。"));
    }
    if request.packages.is_some() != (action == "deploy") {
        return Err(invalid("3DMigoto 部署请求缺少对应的版本，或取消请求携带了版本。"));
    }
    Ok(Operation::Active(request))
}

#[cfg(test)]
#[test]
fn rejects_invalid_deployment_before_accessing_task() {
    use serde_json::json;
    let target = json!({"importer":"demo","taskId":"42","mode":"dx11"});
    // 资源移除后的清理与活动部署都只允许字符串协议。
    for mode in [json!(null), json!(["dx11"]), json!({"dx11":null}), json!(""), json!("constructor"), json!("wwmi-dx12-rt")] {
        let mut body = target.clone();
        body["mode"] = mode;
        assert!(read_request("undeploy", body.to_string().as_bytes()).is_err());
        body["gameId"] = body.as_object_mut().unwrap().remove("importer").unwrap();
        assert!(read_request("undeploy-retired", body.to_string().as_bytes()).is_err());
    }
    // 不允许使用其他协议的路径或以数组、空值绕过具名版本检查。
    for versions in [json!({"library":"../v1","importer":"v1"}), json!(["one", "two"]), json!(null)] {
        let mut body = target.clone();
        body["packages"] = versions;
        assert!(read_request("deploy", body.to_string().as_bytes()).is_err());
        assert!(read_request("undeploy", body.to_string().as_bytes()).is_err());
    }
}

fn source(data: &Path, (id, version): (&str, &str), local: &str) -> io::Result<PathBuf> {
    if !version.is_empty() {
        return packages::downloaded(data, id, version);
    }
    // 只有显式未选下载版本时才接受保存的本地来源。
    let path = PathBuf::from(local);
    if !path.is_absolute() {
        return Err(invalid("请选择已下载的版本，或先保存本地资源目录。"));
    }
    Ok(path)
}

fn install(
    (data, task_id, mode): (&Path, &str, MigotoMode),
    target: &super::ImporterStatus,
    (workspace, versions): (&File, &Versions),
) -> io::Result<()> {
    if target.deployment.is_some() {
        return Err(invalid("请先取消已有的 3DMigoto 部署。"));
    }
    // 缓存未完整发布就不能作为部署材料，验证通过前不接触目标目录。
    let library = source(data, (&mode.definition().source, &versions.library), &target.options.library_directory)?;
    let importer = source(data, (&target.importer.id, &versions.importer), &target.options.package_directory)?;
    // 游戏启动仍读取原来的导入器设置；两个下载路径只属于本次部署。
    super::local_mods::prepare_workspace(workspace, mode)?;
    let sources = dx11::Sources { library, importer, bridge: Path::new(&target.options.executable) };
    dx11::install(data, (task_id, mode), (sources, &target.importer.id, versions))
}

// 原生库不使用 WWMI 工作区，目录名只能取自已校验的活动清单。
fn prepare_dx12(task: &File, target: &super::ImporterStatus, mode: MigotoMode) -> io::Result<()> {
    if mode.protocol() != Protocol::Native {
        return super::local_mods::prepare_workspace(task, mode);
    }
    let pin = target.importer.overtone.as_ref().ok_or_else(|| invalid("缺少 Overtone 游戏映射。"))?;
    super::local_mods::overtone::prepare(task, (&pin.library, mode))?;
    Ok(())
}

fn install_dx12(
    data: &Path,
    (task, mode): (&str, MigotoMode),
    (target, versions): (&mut super::ImporterStatus, Versions),
) -> io::Result<()> {
    // 只有原版 WWMI 的核心来源可由用户选择，其余 DX12 资源全部固定。
    if !versions.library.is_empty() || (mode.protocol() != Protocol::Addon && !versions.importer.is_empty()) {
        return Err(invalid("DX12 部署只能使用当前清单登记的固定版本。"));
    }
    dx12_deployment::deploy((data, task), (&target.importer, &target.options), (mode, &versions.importer))?;
    target.dx12_deployments.push(mode);
    Ok(())
}

// 保存过的选项和缓存只授权当前任务；旧页面不应跨重装复用选择。
fn check_task(current: Option<&str>, expected: &str) -> io::Result<()> {
    if current != Some(expected) {
        return Err(invalid("游戏安装任务已改变，请刷新后重试 3DMigoto 部署操作。"));
    }
    Ok(())
}

fn remove(target: &mut super::ImporterStatus, (data, task): (&Path, &str), mode: MigotoMode) -> io::Result<()> {
    if mode.protocol() == Protocol::Importer && target.deployment_mode.is_some_and(|deployed| deployed != mode) {
        return Err(invalid("任务的部署位于另一加载器，请刷新后撤销该部署。"));
    }
    // 后端可能已被新版清单移除，清退不要求对应模式仍能启动。
    deployment::remove_deployment(data, task, mode)?;
    if mode.protocol() == Protocol::Importer {
        target.deployment = None;
        target.deployment_mode = None;
    }
    // 撤销一个槽不能覆盖同一游戏的其他部署状态。
    target.dx12_deployments.retain(|deployed| *deployed != mode);
    target.stale_deployments.retain(|deployed| *deployed != mode);
    Ok(())
}

fn apply(target: &mut super::ImporterStatus, (db, data): (&rusqlite::Connection, &Path), request: Request) -> io::Result<()> {
    let task = request.task_id.as_str();
    check_task(target.task_id.as_deref(), task)?;
    let mode = request.mode;
    let Some(versions) = request.packages else {
        return remove(target, (data, task), mode);
    };
    if !target.capabilities.iter().any(|capability| capability.mode == mode) {
        return Err(invalid("当前游戏未登记所选 3DMigoto 模式。"));
    }
    mode.bridge_strategy()?;
    // 与持有同一数据库连接的启动预检核对任务，不凭快照上的编号授权发布。
    let verified = runtime::migoto_deployment_task((db, &target.importer.game_id), mode)?;
    check_task(verified.as_deref(), task)?;
    // 两种部署均使用此导入器已保存的 Bridge，不接受随请求注入新的位置。
    if target.options.executable.is_empty() {
        return Err(invalid("请先保存此导入器的 Bridge 可执行文件。"));
    }
    // 核验任务归属后只准备当前模式的用户目录。
    let workspace = super::local_mods::mode_workspace(db, (&target.importer.game_id, task), mode)?;
    if mode.protocol() != Protocol::Importer {
        prepare_dx12(&workspace, target, mode)?;
        return install_dx12(data, (task, mode), (target, versions));
    }
    install((data, task, mode), target, (&workspace, &versions))?;
    target.deployment = Some(versions);
    target.deployment_mode = Some(mode);
    Ok(())
}

pub(super) fn change(action: &str, input: impl Read) -> io::Result<Snapshot> {
    let request = read_request(action, input)?;
    let _layout = crate::server::filesystem::locations::writer_session()?;
    UserDirs::current()?.open_data_dir()?;
    let data = UserDirs::current()?.data_dir();
    let sources = importers(&data)?;
    let mut db = database::for_user()?;
    let connection = db.connection().map_err(io::Error::other)?;
    // 与关闭开关共用写事务顺序，并持有游戏租约，防止同时运行、卸载或重新部署。
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(io::Error::other)?;
    let mut reply = snapshot(&tx, data, sources)?;
    // 保留租约至事务提交，避免旧任务清理期间启动新的游戏会话。
    let _lease = match request {
        Operation::Active(request) => {
            let target = reply
                .importers
                .iter_mut()
                .find(|row| row.importer.id == request.importer)
                .ok_or_else(|| invalid("3DMigoto 导入器未登记。"))?;
            let lease = guard::game(&target.importer.game_id)?;
            apply(target, (&tx, &reply.data_dir), request)?;
            lease
        }
        Operation::Retired(target) => target.remove(&mut reply)?,
    };
    // 文件系统步骤不可回滚；撤销后提交失败须提示重新盘点。
    let committed = tx.commit();
    committed.map_err(|error| if action == "deploy" { io::Error::other(error) } else { deployment::partial() })?;
    Ok(reply)
}
