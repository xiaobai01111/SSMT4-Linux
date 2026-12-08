//! 游戏操作按目录身份分派；原装队列与外部写入各认自己的凭据。

use super::{Center, Request, Value, change};
use std::{io, path::Path};

// 首装与启动器接单仍走原队列；目录更新不会因此出现在普通下载任务中。
pub(super) fn dispatch(center: &Center<'_>, request: Request) -> io::Result<Value> {
    match request {
        Request::EnqueueGame { game_id, channel, quality } => center.enqueue_game(&game_id, (&channel, &quality)).map(Value::job),
        Request::EnqueueLauncherInstaller(i) => center.enqueue_launcher_installer(&i.game_id, i.job_id.0).map(Value::job),
        command => inspect(center, command),
    }
}

// 预览和分页只投影已核验依据，不改变任何任务阶段。
fn inspect(center: &Center<'_>, request: Request) -> io::Result<Value> {
    match request {
        Request::PreviewRules(i) => crate::server::game_install::rules::preview(&i.game_id, i.job_id.0).map(Value::Rules),
        Request::GameVerificationStatus { game_id, job_id, run_id } => {
            center.games.game_verification_status((&game_id, job_id.0), run_id.0).map(Value::Maintenance)
        }
        command => directory_request(center, command),
    }
}

fn directory_request(center: &Center<'_>, request: Request) -> io::Result<Value> {
    // 只有显式绑定时使用选择器交付的路径；后续从该安装代次解析正文。
    match request {
        Request::BindGameDirectory { game_id, root, channel, entry } => {
            accepted(center.bind_game_directory(&game_id, Path::new(&root), (&channel, &entry)))
        }
        Request::ForgetGameDirectory(i) => accepted(center.forget_game_directory(&i.game_id, i.job_id.0)),
        command => update_request(center, command),
    }
}

fn update_request(center: &Center<'_>, request: Request) -> io::Result<Value> {
    match request {
        Request::GameDirectoryUpdateFiles { game_id, job_id, token, offset } => {
            // 固定大小分页从账本读取，不查询源、重算计划或接触外部文件。
            center.games.game_directory_update_files((&game_id, job_id.0), &token, offset).map(Value::DirectoryUpdateFiles)
        }
        Request::CheckGameDirectoryUpdate { game_id, job_id, quality } => {
            accepted(center.games.check_game_directory_update((&game_id, job_id.0), &quality))
        }
        Request::ApplyGameDirectoryUpdate { game_id, job_id, token } => {
            accepted(center.games.apply_game_directory_update((&game_id, job_id.0), &token))
        }
        command => repair_request(center, command),
    }
}

fn repair_request(center: &Center<'_>, request: Request) -> io::Result<Value> {
    // 校验修复只处理记录的问题项，分页继续读取冻结的修复计划。
    match request {
        Request::RepairFiles { game_id, job_id, token, offset } => {
            center.games.repair_files((&game_id, job_id.0), &token, offset).map(Value::DirectoryUpdateFiles)
        }
        Request::RepairPreview(i) => accepted(center.games.repair_preview((&i.game_id, i.job_id.0))),
        Request::RepairApply(i) => accepted(center.games.repair_apply((&i.game_id, i.job_id.0), &i.token)),
        Request::RepairCancel(i) => accepted(center.games.repair_cancel((&i.game_id, i.job_id.0), &i.token)),
        command => change(center, command),
    }
}

fn accepted(receipt: io::Result<()>) -> io::Result<Value> {
    // 回执表示工作已受理；目标版本和验证结果单独通过状态查询。
    receipt.map(|()| Value::DirectoryChanged { ok: true })
}
