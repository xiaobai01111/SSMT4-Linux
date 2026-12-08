//! 冻结凭据只从任务日志和经校验的计划构造；
//! 不能从可编辑路径构造传输授权。

use super::{
    invalid,
    manifest::{Asset, Hash, Install, Plan},
};
use crate::server::{
    download::{DownloadSpec, TaskId, object_identity},
    game_install::{layout::MEDIA, task_record},
    task_cache as cache, task_id,
};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

// 小压缩块以整块为续传单位，单次中断最多重取 8 MiB。
// 更大的块沿用范围检查点。
const SINGLE_GET_LIMIT: u64 = 8 * 1024 * 1024;

// 此投影只供下载所有权使用，其他业务字段由父任务日志负责解析。
#[derive(serde::Deserialize)]
struct Header {
    id: i64,
    directory: [u8; 16],
    phase: String,
    plan_sha256: Option<String>,
    first_transfer: Option<i64>,
    transfer_count: usize,
    #[serde(default)]
    snowflake_transfers: bool,
}

#[derive(PartialEq, Eq, Copy, Clone)]
pub(crate) enum Disposition {
    Run,
    Pause,
    Cancel,
}

pub(crate) struct Frozen {
    root: PathBuf,
    dir: File,
    header: Header,
    pub(super) plan: Plan,
}

impl Frozen {
    pub(crate) fn load(root: &Path, parent: i64) -> io::Result<Self> {
        let (_, dir) = cache::open_task(root, parent)?;
        let header = task_record::load(parent, &dir)?.ok_or_else(|| invalid("游戏父任务未提交"))?;
        Self::inspect_header(root, dir, header).map(|(plan, _)| plan)
    }

    // 盘点传入已经核对过的父目录，并沿用同一份冻结计划句柄。
    pub(in crate::server::game_install) fn inspect(
        (root, parent): (&Path, i64),
        dir: File,
        db: &rusqlite::Connection,
    ) -> io::Result<(Self, File)> {
        let header = task_record::load_from(db, parent, &dir)?.ok_or_else(|| invalid("游戏父任务未提交"))?;
        Self::inspect_header(root, dir, header)
    }

    fn inspect_header(root: &Path, dir: File, header: Header) -> io::Result<(Self, File)> {
        let digest = header.plan_sha256.as_deref().ok_or_else(|| invalid("游戏计划未冻结"))?;
        let (plan, file) = Plan::inspect(&dir, digest)?;
        // 空编号段无法区分未派工和丢失映射，因此拒绝空计划。
        let count = header.transfer_count;
        if count == 0 || count != plan.assets.len() || header.first_transfer.is_none_or(|n| n <= header.id) {
            return Err(invalid("父任务或内部编号范围与冻结成员不符"));
        }
        let frozen = Self { root: root.into(), dir, header, plan };
        // 校验末项可以同时证明整个闭区间都落在正 i64 内。
        frozen.id_at(count - 1)?;
        Ok((frozen, file))
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
    pub(crate) fn parent(&self) -> i64 {
        self.header.id
    }
    pub(crate) fn digest(&self) -> &str {
        self.header.plan_sha256.as_deref().expect("已冻结计划")
    }
    pub(in crate::server::game_install) fn plan(&self) -> &Plan {
        &self.plan
    }

    // 保留的内部编号与父号无关；只有序号偏移可参与映射。
    pub(crate) fn id_at(&self, index: usize) -> io::Result<TaskId> {
        if index >= self.header.transfer_count {
            return Err(invalid("游戏成员序号越界"));
        }
        self.header
            .first_transfer
            .and_then(|first| task_id::member(first, index, self.header.snowflake_transfers))
            .map(TaskId)
            .ok_or_else(|| invalid("游戏成员编号无效或溢出"))
    }

    // 每次控制检查只查询父记录，绝不重复解析整份文件树。
    pub(crate) fn disposition(&self) -> io::Result<Disposition> {
        let (_, current) = cache::open_task(&self.root, self.parent())?;
        let h: Header = task_record::load(self.parent(), &current)?.ok_or_else(|| invalid("游戏父任务未提交"))?;
        if object_identity(&current)? != object_identity(&self.dir)?
            || h.directory != self.header.directory
            || h.plan_sha256 != self.header.plan_sha256
            || h.first_transfer != self.header.first_transfer
            || h.transfer_count != self.header.transfer_count
            || h.snowflake_transfers != self.header.snowflake_transfers
        {
            return Err(invalid("游戏任务目录或冻结凭据被替换"));
        }
        match h.phase.as_str() {
            // 提交 queued 不授权联网；
            // 恢复和显式继续须先落盘 downloading。
            "downloading" => Ok(Disposition::Run),
            "queued" | "pausing" | "paused" => Ok(Disposition::Pause),
            "cancelling" | "cancelled" | "failed" => Ok(Disposition::Cancel),
            _ => Err(invalid("当前游戏阶段不允许派工")),
        }
    }

    // 读回证明不能顺手创建缺失目录，
    // 否则目录被替换会被误判为缓存缺失。
    pub(super) fn media(&self, create: bool) -> io::Result<File> {
        if create { cache::child(&self.dir, MEDIA.as_ref()) } else { cache::local_child(&self.dir, MEDIA.as_ref()) }
    }

    pub(super) fn asset(&self, index: usize) -> io::Result<&Asset> {
        let item = self.plan.assets.get(index);
        item.ok_or_else(|| invalid("成员序号越界"))
    }

    pub(crate) fn destination(&self, index: usize, create: bool) -> io::Result<File> {
        let asset = self.asset(index)?;
        parent_of(&self.media(create)?, &asset.path, create)
    }

    // sources 只代表同一个文件的镜像；
    // 分卷序号保留在计划里，不往 URL 数组拼接。
    pub(crate) fn spec(&self, index: usize) -> io::Result<DownloadSpec> {
        let asset = self.asset(index)?;
        let target = self.root.join(self.parent().to_string()).join(MEDIA).join(&asset.path);
        asset_spec((&asset.urls, asset.size, &asset.hash), target, matches!(self.plan.install, Install::Blocks { .. }))
    }
}

// 原地更新沿用相同的摘要、长度和小块连接策略，只变更目的地。
pub(in crate::server::game_install) fn asset_spec(
    (urls, size, hash): (&[String], u64, &Hash),
    target: PathBuf,
    blocks: bool,
) -> io::Result<DownloadSpec> {
    let (sha256, md5) = match hash {
        Hash::Sha256(s) => (Some(decode(s)?), None),
        Hash::Md5(s) => (None, Some(decode(s)?)),
    };
    Ok(DownloadSpec {
        sources: urls.to_vec(),
        expected_length: Some(size),
        target,
        sha256,
        md5,
        launcher_installer: false,
        source_range: None,
        chunks: None,
        connections: (blocks && size <= SINGLE_GET_LIMIT).then_some(1),
        bytes_per_second: None,
    })
}

// 路径已经过正文清单校验，但内核仍须逐层拒绝符号链接、子挂载和不安全目录权限。
pub(crate) fn parent_of(root: &File, path: &str, create: bool) -> io::Result<File> {
    let mut parent = root.try_clone()?;
    for part in Path::new(path).parent().ok_or_else(|| invalid("缺少成员父路径"))?.iter() {
        parent = if create { cache::child(&parent, part)? } else { cache::local_child(&parent, part)? };
    }
    Ok(parent)
}

// 固定宽度解析直接写入输出数组，
// 错误宽度不能截断后继续验证。
pub(crate) fn decode<const N: usize>(s: &str) -> io::Result<[u8; N]> {
    if s.len() != 2 * N || !s.is_ascii() {
        return Err(invalid("冻结摘要长度无效"));
    }
    let mut bytes = [0; N];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| invalid("摘要含非十六进制字符"))?;
    }
    Ok(bytes)
}
