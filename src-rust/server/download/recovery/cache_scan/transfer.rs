//! 私有传输按父任务的冻结请求识别；
//! 盘点不构建调度索引，也不执行恢复。

use super::super::{
    DownloadSpec, Frozen, Phase, Record, Slot, Stage, TaskId, TransferJournal, cache, game_members, identity, index, invalid, ledger,
    reconcile, request, retry, version_jobs,
};
use crate::server::filesystem::descriptor;
use std::{
    fs::{self, File},
    io::{self, BufReader},
    path::{Path, PathBuf},
};

pub(crate) struct CacheTransfer {
    path: PathBuf,
    directory: File,
    transfer: File,
    request: File,
    record: Record,
    spec: DownloadSpec,
}

// 仅枚举已经建立的传输槽，未派发的数万项冻结成员无需逐个查磁盘。
pub(crate) fn cache_game_members(
    frozen: &Frozen,
    (path, task): (&Path, &File),
    mut visit: impl FnMut(usize, CacheTransfer) -> io::Result<()>,
) -> io::Result<()> {
    let directory = match cache::local_child(task, "transfers".as_ref()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let path = path.join("transfers");
    for item in fs::read_dir(descriptor(&directory))? {
        let name = item?.file_name();
        let Some(member) = index::canonical_index(&name) else {
            continue;
        };
        let child = cache::local_child(&directory, &name)?;
        if let Some(entry) = CacheTransfer::game((frozen, member), (path.join(name), child))? {
            visit(member, entry)?;
        }
    }
    Ok(())
}

impl CacheTransfer {
    fn game((frozen, member): (&Frozen, usize), at: (PathBuf, File)) -> io::Result<Option<Self>> {
        let Some(held) = Self::load(at, frozen.id_at(member)?)? else {
            return Ok(None);
        };
        // 父号、成员序号、请求和计划摘要都要一致，
        // 不能借用另一个分卷的日志。
        TransferJournal::check_member((frozen, Slot { parent: frozen.parent(), member }), &held.record, &held.spec)?;
        Ok(Some(held))
    }

    pub(crate) fn component((path, task): (&Path, &File), id: i64) -> io::Result<Option<Self>> {
        // 组件传输使用已固定的同一任务目录，
        // 不能根据归档文件名新建所有者。
        let Some(held) = Self::load((path.to_owned(), task.try_clone()?), TaskId(id))? else {
            return Ok(None);
        };
        version_jobs::check_cache((path, task), (&held.record, &held.spec))?;
        Ok(Some(held))
    }

    fn load((path, directory): (PathBuf, File), id: TaskId) -> io::Result<Option<Self>> {
        let Some(transfer) = cache::open_record(&directory, "transfer.json".as_ref())? else {
            return Ok(None);
        };
        let record: Record = serde_json::from_reader(BufReader::new(&transfer))?;
        record.validate(id)?;
        let request = cache::open_record(&directory, "request.json".as_ref())?.ok_or_else(|| invalid("子传输缺少已冻结请求"))?;
        let spec = request::inspect(&request, id, record.path.clone())?;
        Ok(Some(Self { path, directory, transfer, request, record, spec }))
    }

    pub(crate) fn phase(&self) -> Phase {
        self.record.phase
    }
    pub(crate) fn generation(&self) -> i64 {
        self.record.key.number
    }
    // 遇到未结的旧暂存或发布意图时，
    // 父任务的终态不能清除整个分包依赖。
    pub(crate) fn holds_target(&self) -> bool {
        self.record.phase.holds_destination()
            || self.record.retired.is_some()
            || (self.record.publication.is_some() && self.record.phase != Phase::Completed)
    }

    pub(crate) fn owns_archive(&self, file: &File) -> io::Result<bool> {
        let Some(proof) = self.record.publication else {
            return Ok(false);
        };
        if !matches!(self.record.phase, Phase::Completed | Phase::Publishing) {
            return Ok(false);
        }
        // SHA-512 由组件安装器检查，
        // 下载层只能证明这份独占正文和冻结请求的归属。
        let matches = Some(proof.length) == self.spec.expected_length
            && self.spec.sha256.is_none_or(|hash| hash == proof.digest && proof.integrity == super::super::super::Integrity::Verified);
        Ok(matches && file.metadata()?.len() == proof.length && self.record.stage.as_ref().map(|stage| stage.data) == Some(identity(file)?))
    }

    pub(crate) fn staged_payload(&self) -> io::Result<Option<(PathBuf, File)>> {
        // 盘点返回原数据句柄；真正删除前要在业务锁内重开父目录和暂存名。
        self.staged()?.map(|(path, stage)| Ok((path, stage.file().try_clone()?))).transpose()
    }

    // 快照的寻址白名单沿用各写入协议的规范文件名，不在游戏层复制代号、偏移解析器。
    pub(crate) fn journal_name(name: &str) -> bool {
        matches!(name, "transfer.json" | "request.json") || retry::generation(name).is_some() || ledger::journal_name(name)
    }

    // 结算后的目录可能有无关或损坏日志；只有冻结任务和请求都成立才归档其余逐件凭据。
    pub(crate) fn retire_at(
        source: (&Frozen, usize),
        at: (&Path, &File),
        mut visit: impl FnMut([u8; 16], &str, &File) -> io::Result<()>,
    ) -> io::Result<()> {
        use crate::server::game_install::retire::candidate;
        let name = source.1.to_string();
        let Some(dir) = candidate(cache::local_child(at.1, name.as_ref()))? else {
            return Ok(());
        };
        let Some(entry) = candidate(Self::game(source, (at.0.join(name), dir)))?.flatten() else {
            return Ok(());
        };
        // 探测时区分证据不足与活跃成员；后者意味着父任务交接屏障还没完成。
        if entry.phase() != Phase::Completed || entry.holds_target() {
            return Err(invalid("不能退役尚未成功结算的游戏成员"));
        }
        let parent = super::super::object_identity(&entry.directory)?;
        let mut leaf = |name: &str, file: &File| visit(parent, name, file);
        // 这里的回调只能收到日志名；外盘正文、旧暂存和发布目标都不在其寻址范围内。
        leaf("transfer.json", &entry.transfer)?;
        leaf("request.json", &entry.request)?;
        let retry_key = (entry.record.key, entry.spec.sources.len());
        retry::inspected_generations(&entry.directory, retry_key, &mut leaf)?;
        ledger::inspect_leaves::<true>(&entry.directory, (&entry.record, &entry.spec), leaf)
    }

    pub(crate) fn logs(&self, mut visit: impl FnMut(PathBuf, &File) -> io::Result<()>) -> io::Result<()> {
        // 删除后仍须验证剩余分卷，保留这些权属和重新对账使用的日志。
        visit(self.path.join("transfer.json"), &self.transfer)?;
        visit(self.path.join("request.json"), &self.request)?;
        let (name, file) = retry::inspect(&self.directory, self.record.key, self.spec.sources.len())?;
        visit(self.path.join(name.as_ref()), &file)?;
        if self.record.stage.is_some() {
            ledger::inspect(&self.directory, (&self.record, &self.spec), |name, file| visit(self.path.join(name), file))?;
        }
        Ok(())
    }

    pub(crate) fn payloads(&self, parent: &File, mut visit: impl FnMut(PathBuf, &File) -> io::Result<()>) -> io::Result<()> {
        // 同一个目录 inode 才有权解释发布和暂存名，
        // 已经移入正式游戏的目录由调用方排除。
        if identity(parent)? != self.record.location.0 {
            return Err(invalid("子传输正文父目录已换绑"));
        }
        if let Some(file) = self.published(parent)? {
            visit(self.record.path.clone(), &file)?;
        }
        if let Some((path, stage)) = self.staged()? {
            visit(path, stage.file())?;
        }
        Ok(())
    }

    fn published(&self, parent: &File) -> io::Result<Option<File>> {
        // 发布阶段也可能已经执行改名；
        // 这时只计量原 inode，父阶段仍保护它。
        if !matches!(self.record.phase, Phase::Completed | Phase::Publishing) {
            return Ok(None);
        }
        let Some(file) = cache::open_record(parent, &self.record.location.1)? else {
            return Ok(None);
        };
        game_members::check_publication((&self.record, &self.spec), &file)?;
        if Some(file.metadata()?.len()) != self.spec.expected_length {
            return Err(invalid("游戏成员长度与发布凭据不符"));
        }
        Ok(Some(file))
    }

    fn staged(&self) -> io::Result<Option<(PathBuf, Stage)>> {
        // 完成回执的正文已改名。事后同名重建不得再次被标成应用暂存。
        if self.record.phase == Phase::Completed {
            return Ok(None);
        }
        let Some(saved) = &self.record.stage else {
            return Ok(None);
        };
        match Stage::pin(&reconcile::anchor(&self.record)?, &saved.name, (saved.directory, saved.data)) {
            Ok(stage) => Ok(Some((self.record.path.with_file_name(&saved.name).join("data"), stage))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}
