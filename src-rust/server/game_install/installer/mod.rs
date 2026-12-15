//! 下载完成只生成确认凭据。宿主确认、独立监督与退出后的正式登记是三个不同的边界。

mod attempt;
mod media;
mod pe;
mod runtime;
mod supervisor;
#[cfg(test)]
mod tests;

use super::{layout, manifest::Plan, verification::hex};
use crate::server::{filesystem::storage_volume, task_cache};
pub(crate) use attempt::Observation;
pub(super) use attempt::retire_attempt;
use media::Evidence;
pub(super) use media::retire_media;
use serde::Serialize;
use std::{ffi::OsStr, fs::File, io, path::PathBuf, process::ExitCode};

pub(super) fn cache_lease(task: &File, attempted: bool) -> io::Result<Option<File>> {
    // 正常安装可能从未启动向导。已记录尝试需要原锁，不能用新 inode 替代。
    match attempt::lock(task) {
        Err(error) if !attempted && error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}
#[cfg(test)]
pub(super) use tests::image as cache_test_image;

const EVIDENCE: &str = "installer-media.json";
// 父任务编号用于定位，摘要用于授权；仅提供一个数字不能确认或恢复安装器。
type Job<'a> = (i64, &'a str);
fn bad(s: &'static str) -> io::Error {
    io::Error::other(s)
}

fn directory(id: i64) -> io::Result<File> {
    // 使用存储布局下现存的任务目录，确认和观察共享同一份锁与尝试凭据。
    let dirs = crate::server::filesystem::UserDirs::current()?;
    Ok(task_cache::open_task(&dirs.data_dir().join("cache"), id)?.1)
}

// 确认页也要绑定冻结修订；不从资源服务器重新取得显示信息。
fn evidence(task: &File, sha: &str) -> io::Result<Evidence> {
    let data: Evidence = task_cache::load(task, EVIDENCE.as_ref())?.ok_or_else(|| bad("缺少已验安装器确认凭据"))?;
    if data.sha != sha {
        return Err(bad("安装器凭据不属于当前冻结计划"));
    }
    Ok(data)
}

pub(super) fn prepare_at(task: &File, (sha, plan): (&str, &Plan), (dirs, roots): ((&File, &File), [[u8; 16]; 4])) -> io::Result<()> {
    // 恢复准备阶段只能补齐同一组 inode 的凭据，不为后来出现的同名目录续签。
    if let Some(prior) = task_cache::load::<Evidence>(task, EVIDENCE.as_ref())? {
        if prior.sha != sha {
            return Err(bad("安装器凭据不属于当前冻结计划"));
        }
        prior.bind(dirs, plan)?;
        return attempt::create_lock(task);
    }
    // 已恢复的部署沿用部署根的历史身份；没有执行授权，只建立专用锁和确认回执。
    let (data, _) = Evidence::capture((sha, plan), dirs, (roots.map(storage_volume::unpack), None))?;
    attempt::create_lock(task)?;
    task_cache::save(task, EVIDENCE.as_ref(), &data)
}

// 解包完成并成功登记后，只认领已逐件认证的 setup，旁边的未知文件不继承这个凭据。
pub(super) fn cache_setup(task: &File, (sha, plan): (&str, &Plan), dirs: (&File, &File)) -> io::Result<Option<(PathBuf, File)>> {
    let Some(data) = task_cache::load::<Evidence>(task, EVIDENCE.as_ref())? else {
        return Ok(None);
    };
    if data.sha != sha {
        return Err(bad("安装器凭据不属于当前冻结计划"));
    }
    match data.bind(dirs, plan) {
        Ok(bound) => Ok(Some((PathBuf::from(data.setup), bound.setup))),
        // 已有合法清理或卸载，setup 或已登记本体会自然缺失，不再提供可回收对象。
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 所有路径仅供用户核对，前端只能回传 key，不能修改目的地。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Details {
    job_id: String,
    game_id: String,
    source: String,
    setup: String,
    sha256: String,
    game_dir: String,
    prefix: String,
    windows_dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    windows_prefix_entry: Option<String>,
    runtimes: Vec<runtime::Runtime>,
    unavailable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable_code: Option<&'static str>,
}

// 仅用于确认页；在原缓冲中转换路径分隔符，不接受界面传回的执行位置。
fn display_prefix_entry(path: &str) -> String {
    let mut text = String::with_capacity(3 + path.len());
    text.push_str("C:\\");
    text.extend(path.chars().map(|ch| if ch == '/' { '\\' } else { ch }));
    text
}

pub(crate) fn details(id: i64, sha: &str) -> io::Result<Details> {
    let data = evidence(&directory(id)?, sha)?;
    let game = data.game_id.clone();
    crate::server::game_launch::runtime::for_game(&game, |_| inspect_runtime(id, data))
}

fn inspect_runtime(id: i64, data: Evidence) -> io::Result<Details> {
    let paths = layout::paths(id, &data.folder)?;
    let (runtimes, mut unavailable, mut unavailable_code) = match runtime::candidates() {
        Ok(items) if items.is_empty() => (items, Some("未找到可执行的本地 Proton".into()), Some("DOWNLOAD_NO_LOCAL_PROTON")),
        Ok(items) => (items, None, None),
        Err(e) => (Vec::new(), Some(e.to_string()), crate::UiIssue::from_io(&e).map(|issue| issue.code)),
    };
    // 无运行时也可查看来源、摘要与两个真实目的地，修正环境无需重下介质。
    if unavailable.is_none()
        && let Err(error) = runtime::launcher()
    {
        unavailable_code = crate::UiIssue::from_io(&error).map(|issue| issue.code);
        unavailable = Some(error.to_string());
    }
    Ok(Details {
        job_id: id.to_string(),
        game_id: data.game_id,
        source: data.source,
        setup: data.setup,
        sha256: data.digest,
        game_dir: paths.game.to_string_lossy().into_owned(),
        prefix: paths.prefix.to_string_lossy().into_owned(),
        windows_dir: format!("G:\\{}", data.folder),
        windows_prefix_entry: data.prefix_entry.as_deref().map(display_prefix_entry),
        runtimes,
        unavailable,
        unavailable_code,
    })
}

pub(crate) fn confirm(job: Job<'_>, key: &str, running: impl FnOnce(&str) -> io::Result<()>) -> io::Result<()> {
    let task = directory(job.0)?;
    // 先检查可修正的环境条件，缺少图形会话或 Proton 不消耗一次执行授权。
    let media = evidence(&task, job.1)?;
    crate::server::game_launch::runtime::for_game(&media.game_id, |_| runtime::selected(key)).map(drop)?;
    // 持有锁直到监督助手继承，两个页面不能同时取得同一任务的执行权。
    let guard = attempt::lock(&task)?;
    let attempt = attempt::Attempt::fresh(&task, job.1, key)?;
    // 不可逆动作之前先与父日志达成 running 屏障。此处之后崩溃只能观察，不得补跑。
    running(&attempt.token)?;
    attempt.save(&task)?;
    supervisor::spawn(job.0, &attempt.token, guard)
}

// 监督进程可以比宿主活得更久；仅凭父任务编号不能认领它的退出结果。
pub(crate) fn observe(job: Job<'_>, token: &str) -> io::Result<Observation> {
    let task = directory(job.0)?;
    attempt::result(&task, job, token)
}

pub(crate) fn supervisor_exit() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(supervisor::FLAG)) {
        return None;
    }
    // 仅本地程序私有分派；无论参数是否正确，都不进入普通桌面或下载宿主入口。
    let result = supervisor::arguments(args).and_then(|(id, token)| supervisor::run(id, &token));
    Some(if result.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}
