//! 桌面只能选择已下载的版本，不能指定部署目标或向执行器传入任意目录。

use super::{MigotoMode, Snapshot, deployment, dx12_deployment, importers, invalid, ownership, packages, snapshot};
use crate::server::{database, filesystem::UserDirs, game_install::guard, game_launch::runtime};
use rusqlite::TransactionBehavior;
use serde::{Deserialize, Serialize};
use serde_json::json;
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
    packages: Option<Versions>,
}

fn read_request(action: &str, input: impl Read) -> io::Result<Request> {
    // 在查询活动配置和获取游戏锁之前拒绝超限或动作不匹配的请求。
    let mut bytes = Vec::new();
    input.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(invalid("3DMigoto 部署请求过长。"));
    }
    let request: Request = serde_json::from_slice(&bytes)?;
    if request.packages.is_some() != (action == "deploy") {
        return Err(invalid("3DMigoto 部署请求缺少对应的版本，或取消请求携带了版本。"));
    }
    Ok(request)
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

fn install((data, task_id): (&Path, &str), target: &super::ImporterStatus, (workspace, versions): (&File, &Versions)) -> io::Result<()> {
    if target.deployment.is_some() {
        return Err(invalid("请先取消已有的 3DMigoto 部署。"));
    }
    if target.options.executable.is_empty() {
        return Err(invalid("请先保存此导入器的 Bridge 可执行文件。"));
    }
    // 缓存未完整发布就不能作为部署材料，验证通过前不接触目标目录。
    let library = source(data, ("xxmi-libs", &versions.library), &target.options.library_directory)?;
    let importer = source(data, (&target.importer.id, &versions.importer), &target.options.package_directory)?;
    // 游戏启动仍读取原来的导入器设置；两个下载路径只属于本次部署。
    super::local_mods::prepare_workspace(workspace)?;
    let input = json!({"dataDir": data, "taskId": task_id,
        "options": {"executable": target.options.executable, "packageDirectory": importer, "libraryDirectory": library},
        "deployment": {"importerId": target.importer.id, "packages": versions}});
    ownership::install_dx11(data, task_id, &input)
}

fn remove_deployment(target: &mut super::ImporterStatus, data: &Path, (task, mode): (&str, MigotoMode)) -> io::Result<()> {
    // 不要求游戏磁盘在线；只清理当前登记任务的所选模式。
    // 完成清理才更新回执中的部署状态；错误不会把尚在位的模式隐藏。
    if mode == MigotoMode::Dx11 {
        deployment::undeploy(data, task)?;
        target.deployment = None;
    } else {
        dx12_deployment::undeploy(data, task, mode)?;
        target.dx12_deployments.retain(|deployed| *deployed != mode);
    }
    Ok(())
}

fn install_dx12(
    data: &Path,
    (task, mode): (&str, MigotoMode),
    (target, versions): (&mut super::ImporterStatus, Versions),
) -> io::Result<()> {
    // 只有原版 WWMI 的核心来源可由用户选择，其余 DX12 资源全部固定。
    if !versions.library.is_empty() || (mode != MigotoMode::WwmiDx12 && !versions.importer.is_empty()) {
        return Err(invalid("DX12 部署只能使用当前清单登记的固定版本。"));
    }
    if target.options.executable.is_empty() {
        return Err(invalid("请先保存此导入器的 Bridge 可执行文件。"));
    }
    dx12_deployment::deploy((data, task), (&target.importer, &target.options), (mode, &versions.importer))?;
    target.dx12_deployments.push(mode);
    Ok(())
}

fn apply(target: &mut super::ImporterStatus, (db, data): (&rusqlite::Connection, &Path), request: Request) -> io::Result<()> {
    let changed = || invalid("游戏安装任务已改变，请刷新后重试 3DMigoto 部署操作。");
    let task = request.task_id.as_str();
    if target.task_id.as_deref() != Some(task) {
        return Err(changed());
    }
    let mode = request.mode;
    let Some(versions) = request.packages else {
        return remove_deployment(target, data, (task, mode));
    };
    let verified = runtime::migoto_deployment_task((db, &target.importer.game_id), mode)?;
    // 与持有同一数据库连接的启动预检核对任务，不凭快照上的编号授权发布。
    if verified.as_deref() != Some(task) {
        return Err(changed());
    }
    // 保持工作区核对的顺序；DX12 校验后不会迁移旧 Mod 目录。
    let workspace = super::local_mods::mode_workspace(db, (&target.importer.game_id, task), mode)?;
    if mode != MigotoMode::Dx11 {
        return install_dx12(data, (task, mode), (target, versions));
    }
    install((data, task), target, (&workspace, &versions))?;
    target.deployment = Some(versions);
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
    let target =
        reply.importers.iter_mut().find(|row| row.importer.id == request.importer).ok_or_else(|| invalid("3DMigoto 导入器未登记。"))?;
    let _lease = guard::game(&target.importer.game_id)?;
    apply(target, (&tx, &reply.data_dir), request)?;
    // 文件系统步骤不可回滚；撤销后提交失败须提示重新盘点。
    let committed = tx.commit();
    committed.map_err(|error| if action == "undeploy" { deployment::partial() } else { io::Error::other(error) })?;
    Ok(reply)
}
