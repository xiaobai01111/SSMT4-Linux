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
        Request::GameDirectoryUpdateFiles { game_id, job_id, token, offset } => {
            // 固定大小分页从账本读取，不查询源、重算计划或接触外部文件。
            center.games.game_directory_update_files((&game_id, job_id.0), &token, offset).map(Value::DirectoryUpdateFiles)
        }
        command => directory_request(center, command),
    }
}

fn directory_request(center: &Center<'_>, request: Request) -> io::Result<Value> {
    let receipt = match request {
        Request::BindGameDirectory { game_id, root, channel, entry } => {
            center.bind_game_directory(&game_id, Path::new(&root), (&channel, &entry))
        }
        Request::ForgetGameDirectory(i) => center.forget_game_directory(&i.game_id, i.job_id.0),
        Request::CheckGameDirectoryUpdate { game_id, job_id, quality } => {
            center.games.check_game_directory_update((&game_id, job_id.0), &quality)
        }
        Request::ApplyGameDirectoryUpdate { game_id, job_id, token } => {
            center.games.apply_game_directory_update((&game_id, job_id.0), &token)
        }
        command => return change(center, command),
    };
    // 回执表示工作已受理；目标版本和验证结果单独通过状态查询。
    receipt.map(|()| Value::DirectoryChanged { ok: true })
}
