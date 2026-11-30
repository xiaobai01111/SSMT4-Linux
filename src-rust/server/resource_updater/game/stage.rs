//! 全包校验后才发布就绪目录。断电后仍可从它重做每个原子写入，描述符最后生效。

use super::super::cache::{GAME_DONE as DONE, GAME_READY as READY, GAME_STAGE as STAGE};
use super::{
    super::invalid,
    files,
    model::{self, DESCRIPTOR, DataFile, FILE_LIMIT, Game, Package},
};
use crate::server::filesystem::{clear_directory, descriptor, open_child, remove_held_dir};
use rustix::fs::{Mode, OFlags, RenameFlags, ResolveFlags, mkdirat, openat2, renameat_with};
use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::Path,
};

const META_LIMIT: usize = 4 * 1024 * 1024;

/// 保存已固定提交中的原始描述符，以便最终逐字节发布。
pub(super) struct Candidate {
    pub folder: String,
    pub bytes: Vec<u8>,
    pub package: Package,
}

impl Candidate {
    pub(super) fn remote_version(&self, source: &impl super::super::git_source::Source) -> io::Result<super::GameVersion> {
        let item = self.package.files.iter().find(|file| file.path == "sources.toml").ok_or_else(|| invalid("游戏交付单缺少配置"))?;
        let bytes = verified_download(item, |file| source.read_game(&format!("Game/{}/{}", self.folder, file.path), file.size))?;
        let game = Game::from_bytes(&self.folder, &bytes)?;
        if game.id != self.package.id {
            return Err(invalid("游戏配置与交付单标识不一致"));
        }
        Ok(game.version)
    }

    /// 目录名取自经过筛选的树，恢复时仍须验证磁盘记录。
    pub fn new(folder: String, bytes: Vec<u8>) -> io::Result<Self> {
        if !model::component(&folder) {
            return Err(invalid("无效的游戏目录名"));
        }
        let package = Package::from_bytes(&bytes)?;
        Ok(Self { folder, bytes, package })
    }

    /// 描述符相同也须验证它声明的文件确实仍在本机。
    pub fn current(&self, root: &File) -> io::Result<bool> {
        let Some(dir) = files::optional(files::directory(root, &self.folder))? else {
            return Ok(false);
        };
        let stored = files::optional(files::read_data(&dir, DESCRIPTOR, META_LIMIT))?;
        if stored.as_deref() != Some(&self.bytes) {
            return Ok(false);
        }
        // 即使版本号相同，本机资源损坏或缺失也可通过正常更新流程修复。
        for entry in &self.package.files {
            if cached(&dir, entry)?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // 文件内容与大小已逐项核验，此处检查配置能否用于游戏注册。
    pub(super) fn verify_entries(&self, staged: &File) -> io::Result<()> {
        let game = Game::from_bytes(&self.folder, &files::read_data(staged, "sources.toml", META_LIMIT)?)?;
        let names: std::collections::HashSet<_> = self.package.files.iter().map(|f| f.path.as_str()).collect();
        if game.id != self.package.id || !game.entries().all(|path| names.contains(path)) {
            return Err(invalid("游戏标识或图像及目录入口与交付清单不一致"));
        }
        // 库内登记成功前确保目标目录入口确实为可解析 JSON。
        let catalog = files::read_data(staged, &game.catalog, FILE_LIMIT)?;
        serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&catalog)?;
        Ok(())
    }

    /// 新恢复树不提供旧目录；活动包则优先复用摘要仍匹配的本机正文。
    pub(super) fn write_package(
        &self,
        staged: &File,
        previous: Option<&File>,
        fetch: impl Fn(&DataFile) -> io::Result<Vec<u8>>,
    ) -> io::Result<()> {
        for item in &self.package.files {
            let local = previous.map(|dir| cached(dir, item)).transpose()?.flatten();
            let bytes = match local {
                Some(bytes) => bytes,
                None => verified_download(item, &fetch)?,
            };
            model::validate_data(&item.path, &bytes)?;
            files::write_data(staged, &item.path, &bytes)?;
        }
        // 入口关系依赖所有正文已可读，因此描述符在整包核验之后才落盘。
        self.verify_entries(staged)?;
        files::write_data(staged, DESCRIPTOR, &self.bytes)
    }
}

// 仅有实际字节与本次发布完全相符时才复用本机对象。
fn cached(root: &File, item: &DataFile) -> io::Result<Option<Vec<u8>>> {
    let bytes = files::optional(files::read_data(root, &item.path, FILE_LIMIT))?;
    Ok(bytes.filter(|data| item.matches(data)))
}

// 活动正文可能在上次重放时已写好。仍需补写时只信任再次核验过的暂存正文。
fn publish_file(staged: &File, live: &File, item: &DataFile) -> io::Result<()> {
    if cached(live, item)?.is_some() {
        return Ok(());
    }
    let bytes = cached(staged, item)?.ok_or_else(|| invalid("游戏数据恢复点损坏"))?;
    files::write_data(live, &item.path, &bytes)
}

// 下载与复用的字节均须通过清单摘要；本机摘要已经在 cached 内验证。
fn verified_download(item: &DataFile, fetch: impl Fn(&DataFile) -> io::Result<Vec<u8>>) -> io::Result<Vec<u8>> {
    let bytes = fetch(item)?;
    if !item.matches(&bytes) {
        return Err(invalid(format!("游戏数据大小或 SHA-256 不符：{}", item.path)));
    }
    Ok(bytes)
}

// 只记录目录身份而不是绝对路径；原树改名后放回仍可重放，替换树则不会误领。
#[derive(serde::Serialize, serde::Deserialize)]
struct Destination<T = String> {
    device: u64,
    inode: u64,
    folder: T,
}

impl Destination {
    fn load(staged: &File) -> io::Result<Self> {
        Self::from_bytes(&files::read_data(staged, "destination", 2048)?)
    }

    fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        Ok(serde_json::from_slice(bytes)?)
    }

    fn matches(&self, root: &File) -> io::Result<bool> {
        let stat = root.metadata()?;
        Ok((self.device, self.inode) == (stat.dev(), stat.ino()))
    }
}

pub(in crate::server::resource_updater) fn cache_members(
    (active, staged): (&File, &File),
    mut observe: impl FnMut(&str, &File) -> io::Result<()>,
) -> io::Result<()> {
    // 归属从已记录的 Game 根和交付单得来，预留目录名不能认领其他叶文件。
    let (marker, bytes) = cache_data(staged, "destination", 2048)?;
    let destination = Destination::from_bytes(&bytes)?;
    if !destination.matches(active)? {
        return Err(invalid("游戏暂存目标已变化"));
    }
    let (descriptor, package) = cache_data(staged, DESCRIPTOR, META_LIMIT)?;
    let candidate = Candidate::new(destination.folder, package)?;
    // 目的地文件和描述符由同一游戏暂存目录提供，计量也继续使用原句柄。
    observe("destination", &marker)?;
    observe(DESCRIPTOR, &descriptor)?;
    for item in candidate.package.files {
        let (file, bytes) = cache_data(staged, &item.path, item.size)?;
        if !item.matches(&bytes) {
            return Err(invalid(format!("游戏暂存摘要不符：{}", item.path)));
        }
        observe(&item.path, &file)?;
    }
    Ok(())
}

fn cache_data(staged: &File, name: &str, limit: usize) -> io::Result<(File, Vec<u8>)> {
    let file = super::super::cache::pin(staged, Path::new(name))?;
    let meta = file.metadata()?;
    // 交付成员由私有普通文件承载。硬链接正文留作未知，避免把共享数据计入恢复包。
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > limit as u64 {
        return Err(invalid(format!("游戏暂存成员类型、引用或长度异常：{name}")));
    }
    // 读取和计量使用所固定的对象，改变过的文件留给业务恢复检查。
    let reader = File::open(descriptor(&file))?;
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    if bytes.len() > limit || (meta.ctime(), meta.ctime_nsec()) != (after.ctime(), after.ctime_nsec()) {
        return Err(invalid(format!("游戏暂存成员已变化：{name}")));
    }
    Ok((file, bytes))
}

// 缓存保留名必须指向本文件系统上的真实子目录；
// bind mount 即使设备号相同也拒绝。
fn work_dir(cache: &File, name: &str) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
    Ok(File::from(openat2(cache, name, flags, Mode::empty(), resolve)?))
}

// 清理和改名均作用于目录项而非打开的句柄，操作前必须再次核对两者身份。
fn ensure_named(cache: &File, name: &str, held: &File) -> io::Result<()> {
    let named = work_dir(cache, name)?.metadata()?;
    let held = held.metadata()?;
    if (named.dev(), named.ino()) != (held.dev(), held.ino()) {
        return Err(invalid("游戏暂存目录已被替换"));
    }
    Ok(())
}

// 先清空已固定目录，再由 remove_held_dir 检查名字是否仍属于该目录。
fn remove_owned(cache: &File, name: &str, held: &File) -> io::Result<()> {
    clear_directory(held)?;
    remove_held_dir(cache, name, held)?;
    cache.sync_all()
}

fn erase(cache: &File, name: &str) -> io::Result<bool> {
    let Some(held) = files::optional(work_dir(cache, name))? else {
        return Ok(false);
    };
    remove_owned(cache, name, &held)?;
    Ok(true)
}

/// 一个发布周期同时固定活动游戏根和日志缓存；两者不能独立替换。
pub(super) struct Live<'a> {
    pub root: &'a File,
    pub cache: &'a File,
}

impl Live<'_> {
    /// 就绪点不可覆盖；最后一个已发布包在登记成功前保留为待扫描标记。
    pub(super) fn install(&self, c: &Candidate, fetch: impl Fn(&DataFile) -> io::Result<Vec<u8>>) -> io::Result<()> {
        self.install_protected(c, fetch, false).map(drop)
    }

    pub(super) fn install_protected(
        &self,
        c: &Candidate,
        fetch: impl Fn(&DataFile) -> io::Result<Vec<u8>>,
        protect: bool,
    ) -> io::Result<Option<String>> {
        let (staged, receipt) = self.stage_package(c, fetch, protect)?;
        self.publish(&staged, c, false)?;
        Ok(receipt)
    }

    // 旧树只提供可验证的正文，不参与暂存目录的创建或回收。
    fn stage_package(
        &self,
        c: &Candidate,
        fetch: impl Fn(&DataFile) -> io::Result<Vec<u8>>,
        protect: bool,
    ) -> io::Result<(File, Option<String>)> {
        let Live { root, cache } = *self;
        let previous = files::optional(files::directory(root, &c.folder))?;
        mkdirat(cache, STAGE, Mode::RWXU)?;
        let staged = work_dir(cache, STAGE)?;
        let result: io::Result<_> = (|| {
            c.write_package(&staged, previous.as_ref(), fetch)?;
            let receipt = Self::prepare_recovery(c, (&staged, previous.as_ref()), protect)?;
            self.mark_ready(&staged, c)?;
            Ok(receipt)
        })();
        let receipt = result.or_else(|error| {
            // 普通失败立即回收；被杀则由下次进入同一缓存锁的恢复过程接手。
            ensure_named(cache, STAGE, &staged)?;
            remove_owned(cache, STAGE, &staged)?;
            Err(error)
        })?;
        cache.sync_all()?;
        Ok((staged, receipt))
    }

    // 可信代次先记录候选；未创建保护计划时，普通发布照常写就绪点。
    fn prepare_recovery(c: &Candidate, (staged, previous): (&File, Option<&File>), protect: bool) -> io::Result<Option<String>> {
        use super::recovery_metadata::observe;
        use crate::server::metadata::resources;
        if !protect {
            return Ok(None);
        }
        let previous = previous.map(|dir| observe(dir, &c.folder)).transpose()?.flatten();
        let (id, staged_value) = observe(staged, &c.folder)?.ok_or_else(|| invalid("缺少待发布的游戏元数据"))?;
        resources::prepare_package(&id, previous.as_ref().map(|(_, v)| v), &staged_value)
    }

    // 登记不能覆盖其他包的游戏标识；记录目的地后才能将正文提升为可重放状态。
    fn mark_ready(&self, staged: &File, c: &Candidate) -> io::Result<()> {
        let Live { root, cache } = *self;
        super::registry::check_owner(root, &c.folder, &c.package.id)?;
        let stat = root.metadata()?;
        let destination = Destination { device: stat.dev(), inode: stat.ino(), folder: &c.folder };
        files::write_data(staged, "destination", &serde_json::to_vec(&destination)?)?;
        staged.sync_all()?;
        ensure_named(cache, STAGE, staged)?;
        Ok(renameat_with(cache, STAGE, cache, READY, RenameFlags::NOREPLACE)?)
    }

    // 描述符标记整包可见；落盘后仍保留 DONE，直到 SQLite 登记提交。
    fn publish(&self, staged: &File, c: &Candidate, replay: bool) -> io::Result<()> {
        let Live { root, cache } = *self;
        let live = open_child(root, Path::new(&c.folder))?;
        for item in &c.package.files {
            publish_file(staged, &live, item)?;
            // 重放即使跳过正文写入，也必须补上前一次崩溃可能漏掉的父目录同步。
            if replay {
                files::sync_parents(&live, &item.path)?;
            }
        }
        files::write_data(&live, DESCRIPTOR, &c.bytes)?;
        if replay {
            files::sync_parents(&live, DESCRIPTOR)?;
        }
        root.sync_all()?;
        // 旧 DONE 清理途中仍有完整 READY；
        // 改名后则始终有新 DONE 提醒重建元数据。
        erase(cache, DONE)?;
        ensure_named(cache, READY, staged)?;
        renameat_with(cache, READY, cache, DONE, RenameFlags::NOREPLACE)?;
        cache.sync_all()
    }
}

/// 只对目标目录句柄一致的交付点重放。
/// 还原整树时，旧记录须等新树验证成功后再清理。
pub(super) fn recover(root: Option<&File>, cache: &File) -> io::Result<bool> {
    erase(cache, STAGE)?;
    let Some(staged) = files::optional(work_dir(cache, READY))? else {
        return Ok(files::optional(work_dir(cache, DONE))?.is_some());
    };
    let destination = Destination::load(&staged)?;
    if let Some(root) = root
        && destination.matches(root)?
    {
        let bytes = files::read_data(&staged, DESCRIPTOR, META_LIMIT)?;
        let c = Candidate::new(destination.folder, bytes)?;
        c.verify_entries(&staged)?;
        super::registry::check_owner(root, &c.folder, &c.package.id)?;
        Live { root, cache }.publish(&staged, &c, true)?;
    }
    Ok(true)
}

/// SQLite 登记已提交。若还留有旧树的就绪点，先原子退出可重放状态，再清理正文。
pub(super) fn registered(root: Option<&File>, cache: &File) -> io::Result<bool> {
    let ready = files::optional(work_dir(cache, READY))?;
    if let Some(ready) = &ready {
        let destination = Destination::load(ready)?;
        if let Some(root) = root
            && destination.matches(root)?
        {
            return Err(invalid("活动游戏发布尚未完成，不能清除恢复点"));
        }
        ensure_named(cache, READY, ready)?;
        renameat_with(cache, READY, cache, STAGE, RenameFlags::NOREPLACE)?;
        cache.sync_all()?;
        ensure_named(cache, STAGE, ready)?;
        remove_owned(cache, STAGE, ready)?;
    }
    // 完整清理这两个交付点才算成功；普通资源登记没有交付点时返回 false。
    Ok(erase(cache, DONE)? || ready.is_some())
}

pub(super) fn descriptor_limit() -> usize {
    META_LIMIT
}

#[cfg(test)]
mod tests;
