//! 桌面只能选择已下载的版本，不能指定部署目标或向执行器传入任意目录。

use super::{Snapshot, deployment, importers, invalid, packages, snapshot};
use crate::server::{database, filesystem::UserDirs, game_install::guard, game_launch::runtime};
use rusqlite::TransactionBehavior;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    io::{self, Read},
    path::Path,
};

// 两个版本分属不同来源；回执与页面使用同一对字段。
#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Versions {
    pub library: String,
    pub importer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    importer: String,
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

fn install(data: &Path, target: &super::ImporterStatus, (task_id, versions): (&str, &Versions)) -> io::Result<()> {
    if target.deployment.is_some() {
        return Err(invalid("请先取消已有的 3DMigoto 部署。"));
    }
    if target.options.executable.is_empty() {
        return Err(invalid("请先保存此导入器的 Bridge 可执行文件。"));
    }
    // 缓存未完整发布就不能作为部署材料，验证通过前不接触目标目录。
    let library = packages::downloaded(data, "xxmi-libs", &versions.library)?;
    let importer = packages::downloaded(data, &target.importer.id, &versions.importer)?;
    // 游戏启动仍读取原来的导入器设置；两个下载路径只属于本次部署。
    super::local_mods::prepare_workspace(task_id)?;
    let input = json!({"dataDir": data, "taskId": task_id,
        "options": {"executable": target.options.executable, "packageDirectory": importer, "libraryDirectory": library},
        "deployment": {"importerId": target.importer.id, "packages": versions}});
    runtime::deploy_migoto(&input)
}

fn apply(target: &super::ImporterStatus, (db, data): (&rusqlite::Connection, &Path), versions: Option<&Versions>) -> io::Result<()> {
    let changed = || invalid("3DMigoto 部署需要已登记的游戏任务。");
    let Some(versions) = versions else {
        // 撤销只需当前任务号，断盘时仍可清理本地下游部署。
        let task = target.task_id.as_deref().ok_or_else(changed)?;
        return deployment::undeploy(data, task);
    };
    // 只核验部署归属，不在写事务内重新初始化安装资源使用的数据库。
    let task = runtime::migoto_deployment_task((db, &target.importer.game_id))?.ok_or_else(changed)?;
    install(data, target, (&task, versions))
}

pub(super) fn change(action: &str, input: impl Read) -> io::Result<Snapshot> {
    let request = read_request(action, input)?;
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
    apply(target, (&tx, &reply.data_dir), request.packages.as_ref())?;
    target.deployment = request.packages;
    let committed = tx.commit();
    committed.map_err(io::Error::other)?;
    Ok(reply)
}
