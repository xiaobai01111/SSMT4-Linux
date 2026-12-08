//! 启动和预检共用 Mod Bridge 的工作区、正文与部署快照规则。

use super::{TargetPurpose, options, publisher_body, resolve_target, worker, worker_input};
use crate::server::{
    filesystem::UserDirs,
    game_launch::options::{Launch, MigotoMode},
    migoto,
    system::System,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

// 关闭任一开关都不要求资源。两者开启时，原生模式不能绕过 Windows Bridge。
pub(super) fn input(
    game: (&Connection, &str),
    (profile, launch): (&Value, &Launch),
    target: Option<&Value>,
) -> io::Result<Option<(Value, File)>> {
    if !launch.migoto_enabled {
        return Ok(None);
    }
    let Some(configured) = migoto::for_game(game)? else {
        return Ok(None);
    };
    if profile["runtime"]["mode"] == "native" {
        return Err(io::Error::other("3DMigoto 需要 Proton；请切回 Proton 或关闭模组后再启动。"));
    }
    let missing = || io::Error::other("3DMigoto 需要可用的受管安装或外部游戏登记。");
    let target = target.ok_or_else(missing)?;
    // 工作区按登记任务编号定位，而不从可能随路径变化的展示信息推导。
    let task = target_task(target).ok_or_else(missing)?;
    let workspace = migoto::local_mods::mode_workspace(game.0, (game.1, task), launch.migoto_mode)?;
    let publisher = migoto_publisher_body(game, launch.migoto_mode, Some(target))?;
    let data = UserDirs::current()?.data_dir();
    let mut input = snapshot((&data, Some(task)), Some(configured), launch.migoto_mode);
    add_publisher_body(&mut input, publisher);
    Ok(Some((input, workspace)))
}

fn add_publisher_body(input: &mut Value, publisher: Option<PathBuf>) {
    // 发行方仍由登记入口启动，Bridge 只接收同一任务已核验的游戏正文。
    if let Some(body) = publisher {
        input["publisherBody"] = json!(body);
    }
}

fn snapshot((data, task): (&Path, Option<&str>), configured: Option<(migoto::Importer, migoto::Options)>, mode: MigotoMode) -> Value {
    let mut input = json!({"dataDir": data, "taskId": task});
    // 只对所选 DX12 路径探测；普通启动和 DX11 依赖不变。
    if mode != MigotoMode::Dx11 {
        input["vulkan64"] = json!(System::vulkan64_status());
        // 驱动状态与部署可用性独立；出错时也把探测结果交给工作器。
        let deployed = configured
            .as_ref()
            .zip(task)
            .ok_or_else(|| io::Error::other("缺少已登记的游戏部署任务。"))
            .and_then(|((importer, options), task)| migoto::deployed_dx12((data, task), mode, (importer, options)));
        // 预检展示部署失败，真正启动读取同一字段并拒绝执行。
        match deployed {
            Ok(fields) => input.as_object_mut().expect("启动快照为对象").extend(fields),
            Err(error) => input["deploymentError"] = json!(error.to_string()),
        }
    }
    add_importer_fields(&mut input, configured);
    input
}

fn add_importer_fields(input: &mut Value, configured: Option<(migoto::Importer, migoto::Options)>) {
    // 两份固定资源声明仍交给工作器，即使这次不从 DX12 部署读取文件。
    let Some((importer, options)) = configured else { return };
    input["importer"] = json!(importer.id);
    input["options"] = json!(options);
    if let Some(original) = importer.wwmi_dx12 {
        input["wwmiDx12"] = json!(original);
    }
    if let Some(dx12) = importer.dx12 {
        input["dx12"] = json!(dx12);
    }
}

fn migoto_publisher_body(game: (&Connection, &str), mode: MigotoMode, target: Option<&Value>) -> io::Result<Option<PathBuf>> {
    let Some(target) = target else {
        return Ok(None);
    };
    match mode {
        MigotoMode::Dx11 if target["entryInPrefix"] == true => {
            let invalid_task = || io::Error::other("无效的游戏任务编号。");
            let job = target_task(target).ok_or_else(invalid_task)?.parse().map_err(|_| invalid_task())?;
            publisher_body(game, job).map(Some)
        }
        // 专用 DX12 模式只支持已登记的直接入口，不绕过发行方启动链。
        MigotoMode::Zzmidx12 | MigotoMode::WwmiDx12 if is_publisher_route(target) => {
            Err(io::Error::other("当前发行方启动链没有已验证的 DX12 本体参数传递方式。"))
        }
        _ => Ok(None),
    }
}

pub(super) fn is_publisher_route(target: &Value) -> bool {
    target["entryInPrefix"] == true || !target["prefixLauncher"].is_null() || !target["launcher"].is_null()
}

pub(super) fn target_task(target: &Value) -> Option<&str> {
    // 任务号是十进制文本，不将它从可能被 JavaScript 舍入的数字反推。
    target["taskId"].as_str()
}

pub(in crate::server::game_launch) fn check(game: (&Connection, &str), profile: Value) -> io::Result<Value> {
    let mode = options(&profile)?.launch.migoto_mode;
    let data = UserDirs::current()?.data_dir();
    // 草稿只选运行模式；DLL 钉选和导入器设置由当前已保存配置提供。
    let configured = migoto::for_check(game, &data)?;
    // 保留离线、换盘和入口错误供工作器呈现；只读取已登记的启动链。
    let (target, error) = match resolve_target(game, TargetPurpose::Check) {
        Ok(target) => (target, None),
        Err(error) => (None, Some(error)),
    };
    let task = target.as_ref().and_then(target_task);
    // 没有具体安装代次的草稿仍可预检，但不能选择工作区。
    if let Some((_, task)) = configured.as_ref().zip(task) {
        migoto::local_mods::mode_workspace(game.0, (game.1, task), mode)?;
    }
    let mut migoto = snapshot((&data, task), configured, mode);
    // 保留入口解析的原始错误，不尝试用 Bridge 的正文查询覆盖它。
    match error.map_or_else(|| migoto_publisher_body(game, mode, target.as_ref()), Err) {
        Ok(body) => add_publisher_body(&mut migoto, body),
        Err(error) => migoto["targetError"] = json!(error.to_string()),
    }
    worker::run("migoto-check", &worker_input(profile, target, Some(migoto)), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_dx12_modes_require_a_direct_registered_route() -> io::Result<()> {
        let db = Connection::open_in_memory().map_err(io::Error::other)?;
        let game = (&db, "example");
        let direct = json!({"entry":"example.exe","entryInPrefix":false,"prefixLauncher":null,"launcher":null});
        // 三种发行方入口都不可当成支持本体参数的直接入口。
        for mode in [MigotoMode::Zzmidx12, MigotoMode::WwmiDx12] {
            for target in [json!({"entryInPrefix":true}), json!({"prefixLauncher":{}}), json!({"launcher":{}})] {
                let error = migoto_publisher_body(game, mode, Some(&target)).unwrap_err();
                assert!(error.to_string().contains("发行方启动链"));
            }
            assert!(migoto_publisher_body(game, mode, Some(&direct))?.is_none());
        }
        Ok(())
    }
}
