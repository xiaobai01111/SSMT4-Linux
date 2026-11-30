//! 不可变请求独立于经常更新的传输记录，恢复时再次走提交入口的约束校验。

use super::{DownloadSpec, TaskId, cache, invalid};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
struct Request<T> {
    task: TaskId,
    spec: T,
}

pub(super) fn save(dir: &Path, task: TaskId, spec: &DownloadSpec) -> io::Result<()> {
    cache::write_json(dir, "request.json", &Request { task, spec })
}

pub(super) fn load(dir: &Path, task: TaskId, target: PathBuf) -> io::Result<DownloadSpec> {
    // 已有传输提交点时请求不能缺失，否则无法还原最初的完整性约束。
    load_optional(dir, task, target)?.ok_or_else(|| invalid("缺少已提交下载的原始请求"))
}

pub(super) fn load_optional(dir: &Path, task: TaskId, target: PathBuf) -> io::Result<Option<DownloadSpec>> {
    let Some(request) = cache::read_json::<Request<DownloadSpec>>(dir, "request.json")? else {
        return Ok(None);
    };
    validate(request, task, target).map(Some)
}

// 盘点复用同一份已固定的请求，读取结果与报告中的磁盘身份一致。
pub(super) fn inspect(file: &File, task: TaskId, target: PathBuf) -> io::Result<DownloadSpec> {
    let request = serde_json::from_reader(BufReader::new(file))?;
    validate(request, task, target)
}

fn validate(request: Request<DownloadSpec>, task: TaskId, target: PathBuf) -> io::Result<DownloadSpec> {
    if request.task != task {
        return Err(invalid("原始请求属于其他任务"));
    }
    let mut spec = request.spec;
    // 目标位置以传输记录为准，不从请求副本中选择另一个发布路径。
    spec.target = target;
    let count = spec.sources.len();
    let spec = spec.validated()?;
    // 重试记录按来源序号引用请求；重新校验不得合并已有来源。
    if spec.sources.len() != count {
        return Err(invalid("持久来源规范化后序号发生了改变"));
    }
    Ok(spec)
}
