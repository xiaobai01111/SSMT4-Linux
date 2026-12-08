//! 只保留有改动的原始成员；正文在发布前逐个流式构造，不另建整棵游戏树。

mod record;
#[cfg(test)]
mod tests;
mod transfer;

use super::{
    Change, Delta, at, invalid,
    sources::{Source, Sources},
};
use crate::server::{
    download::{DownloadManager, DownloadSpec, MemberPlan, TaskId},
    filesystem::{descriptor, open_existing, remove_held_dir, storage_volume},
    game_install::{
        archive::assemble_block_file,
        manifest::{Install, Plan},
        transfer::{Disposition, Stamp, asset_spec},
    },
    task_cache as cache, task_id,
};
use record::Record;
pub(crate) use record::media_high_water;
use std::{
    fs::File,
    io::{self, Seek},
    path::{Path, PathBuf},
};

// 任务号独立于导入登记，更新介质不能继承受管安装的缓存所有权。
const PAYLOAD: &str = "update-assets";

pub(crate) struct Media {
    root: PathBuf,
    task: File,
    payload: Option<File>,
    record: Record,
    // 终态清理时还须证明当前名称仍指向这次核对的两个父记录。
    marker_stamp: Stamp,
    plan: Plan,
    plan_stamp: Stamp,
    member_digest: String,
}

impl Media {
    pub(crate) fn freeze(root: &Path, task: (i64, &File), selection: (&str, &[usize], Option<i64>)) -> io::Result<()> {
        record::activate(root, task, selection)
    }

    // 宿主在共享库核对身份；传入固定句柄，避免重开后信任同名任务。
    pub(crate) fn load(root: &Path, (id, task): (i64, &File), plan_digest: &str) -> io::Result<Self> {
        // 冻结选择日志不是宿主账本，须用账本里的完整计划摘要交叉核对。
        let (record, marker) = Record::load(id, task)?;
        if record.plan_sha != plan_digest {
            return Err(invalid("外部更新完整计划与宿主登记不符"));
        }
        Self::hydrate(root, task.try_clone()?, (record, &marker))
    }

    // 调度器只恢复已登记子任务；父工作线程未明确继续时不自动派发网络请求。
    pub(crate) fn recover(root: &Path, id: i64) -> io::Result<Self> {
        let (_, task) = cache::open_task(root, id)?;
        let (record, marker) = Record::load(id, &task)?;
        Self::hydrate(root, task, (record, &marker))
    }

    fn hydrate(root: &Path, task: File, (record, marker): (Record, &File)) -> io::Result<Self> {
        let payload = payload_at(&task, record.payload)?;
        // 即使入口从未进入网络队列，也从冻结的完整树核对计划摘要。
        let (plan, plan_file) = Plan::inspect(&task, &record.plan_sha)?;
        validate_selection(&plan, &record.assets)?;
        let member_digest = record.member_digest();
        Ok(Self {
            root: root.to_owned(),
            task,
            payload,
            record,
            marker_stamp: Stamp::capture(marker)?,
            plan,
            plan_stamp: Stamp::capture(&plan_file)?,
            member_digest,
        })
    }

    pub(crate) fn plan(&self) -> &Plan {
        &self.plan
    }

    // 子编号按选择中的位置分配；正文仍使用冻结介质表的稳定序号。
    fn asset(&self, member: usize) -> io::Result<(usize, Source<'_>)> {
        let index = *self.record.assets.get(member).ok_or_else(|| invalid("外部更新介质序号越界"))?;
        let source = Sources::new(&self.plan).download(index).ok_or_else(|| invalid("外部更新选中了无效介质"))?;
        Ok((index, source))
    }

    fn open_asset(&self, index: usize) -> io::Result<File> {
        cache::open_record(self.payload()?, index.to_string().as_ref())?.ok_or_else(|| invalid("缺少已下载的外部更新介质"))
    }

    fn payload(&self) -> io::Result<&File> {
        self.payload.as_ref().ok_or_else(|| invalid("外部更新介质目录已缺失"))
    }

    fn check_task(&self) -> io::Result<()> {
        let (_, current) = cache::open_task(&self.root, self.record.id)?;
        if !storage_volume::matches_packed(&current, self.record.task)? {
            return Err(invalid("外部更新任务缓存已换绑"));
        }
        Ok(())
    }

    fn check_selection(&self, (assets, bytes): (&[usize], u64)) -> io::Result<()> {
        // 重试保留预览时选中的成员，不能根据当前外部文件重新选择网络请求。
        if self.record.assets.as_slice() != assets || Sources::new(&self.plan).bytes(assets)? != bytes {
            return Err(invalid("外部更新介质选择与宿主登记不符"));
        }
        self.check_task()
    }

    // 清理不遍历未知对象；私有传输还持有文件证据时也保留父凭据。
    pub(crate) fn retire(&self, manager: &DownloadManager, selection: (&[usize], u64)) -> io::Result<()> {
        self.check_selection(selection)?;
        transfer::retire_members(self, manager)?;
        if !transfers_gone(&self.task)? || !self.clear_payload()? {
            return Ok(());
        }
        if remove_record(&self.task, "plan.json", self.plan_stamp)? && remove_record(&self.task, record::NAME, self.marker_stamp)? {
            remove_empty(&open_existing(&self.root)?, &self.record.id.to_string(), &self.task)?;
        }
        Ok(())
    }

    fn clear_payload(&self) -> io::Result<bool> {
        // 若上次退役在删除正文区后退出，仍可用父计划继续清理两个日志。
        self.payload.as_ref().map_or(Ok(true), |held| remove_empty(&self.task, PAYLOAD, held))
    }
}

impl MemberPlan for Media {
    fn root(&self) -> &Path {
        &self.root
    }
    fn parent(&self) -> i64 {
        self.record.id
    }
    fn digest(&self) -> &str {
        &self.member_digest
    }
    fn is_external_update(&self) -> bool {
        true
    }

    fn id_at(&self, member: usize) -> io::Result<TaskId> {
        self.asset(member)?;
        self.record
            .first
            .and_then(|first| task_id::member(first, member, true))
            .map(TaskId)
            .ok_or_else(|| invalid("外部更新的私有传输编号无效"))
    }

    // 缓存叶名使用冻结介质序号，与外部相对路径完全分离。
    fn destination(&self, member: usize, _: bool) -> io::Result<File> {
        self.asset(member)?;
        payload_at(&self.task, self.record.payload)?.ok_or_else(|| invalid("外部更新介质目录已缺失"))
    }

    fn spec(&self, member: usize) -> io::Result<DownloadSpec> {
        let (index, asset) = self.asset(member)?;
        // 绝对下载目标永远在缓存内，不向调度器传递外部安装树的路径。
        let target = self.root.join(self.record.id.to_string()).join(PAYLOAD).join(index.to_string());
        let blocks = matches!(self.plan.install, Install::Blocks { .. });
        let mut spec = asset_spec((asset.urls, asset.size, asset.hash), target, blocks)?;
        spec.source_range = asset.range;
        Ok(spec)
    }

    // 宿主守卫授权 stage；恢复时传输日志仍强制把非发布阶段降为暂停。
    fn disposition(&self) -> io::Result<Disposition> {
        self.check_task()?;
        Ok(Disposition::Run)
    }
}

// 恢复和派发只能打开原介质目录，不能由缺失的缓存证据反向重建它。
fn payload_at(task: &File, expected: [u8; 16]) -> io::Result<Option<File>> {
    let payload = match cache::local_child(task, PAYLOAD.as_ref()) {
        Ok(payload) => payload,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !storage_volume::matches_packed(&payload, expected)? {
        return Err(invalid("外部更新介质目录已换绑"));
    }
    Ok(Some(payload))
}

fn validate_selection(plan: &Plan, assets: &[usize]) -> io::Result<()> {
    if !matches!(plan.install, Install::Files {} | Install::Blocks { .. } | Install::PatcherPak { .. }) {
        return Err(invalid("此安装介质不支持外部更新"));
    }
    let sources = Sources::new(plan);
    // 已冻结的顺序不去重或重排，容器槽和本地生成的空成员都不能变成下载任务。
    if !assets.is_sorted_by(|a, b| a < b) || assets.iter().any(|&index| sources.download(index).is_none()) {
        return Err(invalid("外部更新选中的介质序号无效"));
    }
    Ok(())
}

pub(crate) struct StagedMedia<'a> {
    media: &'a Media,
    // 不保留每个压缩块的描述符；生成正文时再按原印记固定单个输入。
    stamps: Vec<Option<Stamp>>,
    stop: &'a dyn Fn() -> bool,
}

impl StagedMedia<'_> {
    /// 仅交付完整校验过的正文。
    pub(crate) fn open(&self, change: &Change) -> io::Result<File> {
        self.open_change(change).map_err(|e| at(&change.path, e))
    }

    fn open_change(&self, change: &Change) -> io::Result<File> {
        transfer::check_stop(self.stop)?;
        match &self.media.plan.install {
            Install::Files {} => self.open_asset(change.index),
            Install::PatcherPak { .. } => self.open_patcher_member(change.index),
            Install::Blocks { files, .. } => {
                let file = files.get(change.index).ok_or_else(|| invalid("外部更新正文序号越界"))?;
                // 无名暂存随描述符释放，崩溃不会留下半个成品文件可供误认。
                let mut output = tempfile::tempfile_in(descriptor(self.media.payload()?))?;
                assemble_block_file((|index| self.open_asset(index), file), &mut output, self.stop)?;
                output.rewind()?;
                Ok(output)
            }
            _ => Err(invalid("此安装介质不支持外部更新")),
        }
    }

    fn open_patcher_member(&self, index: usize) -> io::Result<File> {
        let source = Sources::new(&self.media.plan).get(index).ok_or_else(|| invalid("分包正文序号越界"))?;
        if source.range.is_some() && source.size == 0 {
            // 与其他正文相同，空文件也由发布层按清单摘要校验后才替换。
            return tempfile::tempfile_in(descriptor(self.media.payload()?));
        }
        self.open_asset(index)
    }

    fn open_asset(&self, index: usize) -> io::Result<File> {
        // 不以同名或同长文件接管已确认的传输对象，即使变化发生在本轮校验之后。
        let member = self.media.record.assets.binary_search(&index).map_err(|_| invalid("介质不在冻结的外部更新选择中"))?;
        let file = self.media.open_asset(index)?;
        if Some(Stamp::capture(&file)?) != self.stamps[member] {
            return Err(invalid("外部更新介质在校验后发生变化"));
        }
        Ok(file)
    }
}

fn transfers_gone(task: &File) -> io::Result<bool> {
    // 无法访问与不存在不能混为一谈，否则会扔掉仍供恢复使用的父计划。
    match cache::local_child(task, "transfers".as_ref()) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

fn remove_empty(parent: &File, name: &str, held: &File) -> io::Result<bool> {
    // 内核拒绝删除非空目录；陌生成员必须保留在原地。
    match remove_held_dir(parent, name, held) {
        Ok(()) => parent.sync_all().map(|()| true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
        Err(e) => Err(e),
    }
}

fn remove_record(task: &File, name: &str, expected: Stamp) -> io::Result<bool> {
    // 被换成另一 inode 的日志不随本次任务回收。
    let Some(file) = cache::open_record(task, name.as_ref())? else { return Ok(true) };
    if Stamp::capture(&file)? != expected {
        return Ok(false);
    }
    cache::remove_at(task, name).map(|()| true)
}
