//! 下载交付后只做本地操作。文件树整目录移动；
//! 解包失败保留现场，只有中断重放才清理已认领的部分输出。

use super::{
    Deployment, Prepared, conflict, disk,
    journal::{Journal, Step, UNPACKED},
    patcher_pak, seal,
};
use crate::server::game_install::progress::Meter;
use crate::server::game_install::progress::Stage;
use crate::server::{
    download::DownloadManager,
    filesystem::{Root, UserDirs, clear_directory},
    game_install::{
        archive, installer,
        layout::MEDIA,
        manifest::{Install, Pak, loose_files},
        transfer::{self, Frozen, Verified},
    },
};
use std::{collections::HashMap, fs::File, io, path::Path};

// 当轮交接使用私有证明；
// 只有宿主重新打开了任务才允许走磁盘复验。
type Inputs<'a> = (&'a DownloadManager, Option<&'a Verified>);

impl Deployment<'_> {
    fn with_proof<T>(&self, input: Inputs<'_>, root: &File, use_verified: impl FnOnce(&Verified) -> io::Result<T>) -> io::Result<T> {
        if let Some(proof) = input.1 {
            return use_verified(proof);
        }
        // 媒介可能已改为候选树中的原名；
        // 恢复按持久 inode 打开，而不是回退到联网重下。
        let frozen = Frozen::load(&self.cache, self.id)?;
        let proof = transfer::recheck_at(input.0, frozen, (root, self.report))?;
        use_verified(&proof)
    }

    // 已同步的下载正文与相邻安装介质共用此屏障；
    // 遍历生成封印之后仍须匹配传输证明。
    fn verified_seal(&self, (root, expected): (&File, disk::Id), input: Inputs<'_>) -> io::Result<seal::Seal> {
        self.with_proof(input, root, |proof| {
            let seal = seal::tree((root, Some(expected)), false)?;
            proof.check_tree(root, self.report)?;
            Ok(seal)
        })
    }

    fn direct(&self, candidate: &File, j: &Journal, input: Inputs<'_>) -> io::Result<seal::Seal> {
        let dir = disk::relocate((&self.task, MEDIA), (candidate, &self.plan.folder), j.game)?;
        self.verified_seal((&dir, j.game), input)
    }

    fn volumes(&self, verified: &Verified, parts: &[String]) -> io::Result<Vec<archive::Volume>> {
        // 只建立一张路径到资产序号的索引，交付次序始终来自 parts 而非文件名排序。
        let indices: HashMap<_, _> = self.plan.assets.iter().enumerate().map(|(i, a)| (a.path.as_str(), i)).collect();
        parts
            .iter()
            .map(|name| {
                let &i = indices.get(name.as_str()).ok_or_else(|| conflict(name))?;
                let file = verified.open_member(i).map_err(|e| io::Error::new(e.kind(), format!("打开归档卷 {name}：{e}")))?;
                Ok(archive::Volume { file, length: self.plan.assets[i].size, name: name.clone() })
            })
            .collect()
    }

    fn extract_media(&self, dest: &File, verified: &Verified) -> io::Result<()> {
        let Install::Archive { format, parts, root, unpacked_bytes, .. } = &self.plan.install else {
            return Err(conflict("归档动作"));
        };
        self.space(*unpacked_bytes)?;
        let volumes = self.volumes(verified, parts)?;
        archive::extract(&volumes, dest, (archive::Spec { root, format, unpacked_bytes: *unpacked_bytes }, self.report))
    }

    fn assemble<'a>(
        &self,
        verified: &Verified,
        files: &'a [super::super::manifest::ChunkFile],
        (dest, resume, bytes): (&File, bool, u64),
    ) -> io::Result<archive::WrittenFiles<'a>> {
        let mut meter = Meter::start(self.report, Stage::Assembling, (Some(files.len()), Some(bytes)));
        let target = archive::BlockTarget { dir: dest, job: self.id, plan_sha: self.sha, resume };
        archive::expand_blocks((verified, files), (target, &mut meter), |needed| self.space(needed))
    }

    fn extract(&self, (dest, resume): (&File, bool), j: &mut Journal, input: Inputs<'_>) -> io::Result<seal::Seal> {
        let bytes = self.plan.install.unpacked_bytes().ok_or_else(|| conflict("缺少解包大小"))?;
        let media = disk::checked((&self.task, MEDIA), j.media)?;
        self.with_proof(input, &media, |verified| {
            if let Install::Blocks { files, .. } = &self.plan.install {
                let written = self.assemble(verified, files, (dest, resume, bytes))?;
                verified.check_tree(&media, self.report)?;
                return self.seal_blocks(j, dest, written);
            }
            self.extract_media(dest, verified)?;
            // 读取期间若有同一 inode 被原地修改，先前的传输凭据也不能沿用。
            verified.check_tree(&media, self.report)?;
            let mut meter = Meter::start(self.report, Stage::Syncing, (None, Some(bytes)));
            let expected = if self.interactive() { j.media_identity() } else { j.game };
            let seal = seal::inspect((dest, Some(expected)), true, |_, _, meta| {
                meter.add(1, meta.len());
                Ok(())
            })?;
            meter.flush();
            Ok(seal)
        })
    }

    // 分块安装按持久文件凭据恢复；
    // 流式归档从私有目录的起点重放。
    fn clear_partial(&self, dest: &File, resume: bool) -> io::Result<()> {
        if resume && !matches!(self.plan.install, Install::Blocks { .. }) {
            clear_directory(dest)?;
        }
        Ok(())
    }

    fn unpack(&self, candidate: &File, j: &mut Journal, input: Inputs<'_>) -> io::Result<seal::Seal> {
        let dest = match &j.unpacked {
            Some(slot) => slot.place(&self.task, UNPACKED)?,
            None => disk::checked((candidate, &self.plan.folder), j.game)?,
        };
        // 只有本工人上次进入 Extracting 且目标 inode 仍匹配才可清除残片；
        // 完整解码后不再走此分支。
        let resume = j.step == Step::Extracting;
        self.clear_partial(&dest, resume)?;
        j.advance(self, Step::Extracting)?;
        self.extract((&dest, resume), j, input)
    }

    fn unpack_patcher(
        &self,
        (candidate, j): (&File, &mut Journal),
        (packs, bytes): (&[Pak], u64),
        input: Inputs<'_>,
    ) -> io::Result<seal::Seal> {
        let dest = disk::checked((candidate, &self.plan.folder), j.game)?;
        let media = disk::checked((&self.task, MEDIA), j.media)?;
        let loose = || loose_files(&self.plan.assets, packs);
        if j.step != Step::Merging {
            // 此阶段没有移动过任何独立文件，只有已认领的展开残片允许重建。
            self.clear_partial(&dest, j.step == Step::Extracting)?;
            j.advance(self, Step::Extracting)?;
            self.space(bytes)?;
            self.with_proof(input, &media, |verified| {
                archive::extract_patcher_pak(verified, packs, (&dest, bytes, self.report))?;
                verified.check_tree(&media, self.report)
            })?;
            patcher_pak::prepare_merge(&dest, loose())?;
            j.advance(self, Step::Merging)?;
        }
        patcher_pak::relocate((&media, &dest), loose())?;
        self.seal_patcher(j, &dest, packs)
    }

    fn build(&self, j: &mut Journal, input: Inputs<'_>) -> io::Result<()> {
        let candidate = j.mount(self)?;
        let tree = match &self.plan.install {
            Install::Files {} => self.direct(&candidate, j, input)?,
            Install::Archive { .. } | Install::Blocks { .. } => self.unpack(&candidate, j, input)?,
            Install::PatcherPak { packs, unpacked_bytes } => self.unpack_patcher((&candidate, j), (packs, *unpacked_bytes), input)?,
            Install::Installer { .. } => self.verified_seal((&j.media_root(self)?, j.media_identity()), input)?,
            Install::Sophon { .. } => return Err(conflict("Sophon 索引尚未冻结")),
        };
        j.seal = Some(tree);
        j.advance(self, Step::Sealed)
    }

    // 空目录对从未初始化；
    // 预留后 Wine 将一直使用最终绝对路径，不再移动 Prefix。
    fn prepare_installer(&self, j: &mut Journal) -> io::Result<Prepared> {
        if j.step == Step::Sealed {
            let root = j.mount(self)?;
            self.empty_pair(&root, j)?;
            j.advance(self, Step::Reserving)?;
        }
        if j.step == Step::Reserving {
            self.place_final(j)?;
            j.advance(self, Step::Reserved)?;
        }
        if j.step != Step::Reserved {
            return Err(conflict("向导预留阶段"));
        }
        self.check_installer_media(j)?;
        j.advance(self, Step::InstallerReady)?;
        Ok(Prepared::Installer)
    }

    // 持有两端句柄直到安装器保存证据；
    // 原始路径变动不会将 SHA 核对重定向到另一个 EXE。
    fn check_installer_media(&self, j: &Journal) -> io::Result<()> {
        let root = self.final_dir(j)?;
        self.empty_pair(&root, j)?;
        let media = j.media_root(self)?;
        j.seal_matches((&media, j.media_identity()))?;
        // 先持久化 PE、来源及目录证据再允许服务进入等待用户确认；
        // 此处绝不运行 EXE。
        let evidence = installer::prepare_at(&self.task, (self.sha, self.plan), ((&media, &root), j.wizard_roots()));
        evidence.map_err(|e| io::Error::new(e.kind(), format!("验证交互安装介质：{e}")))
    }

    pub(crate) fn prepare<'v>(&self, manager: &'v DownloadManager, verified: Option<&'v Verified>) -> io::Result<Prepared> {
        let mut j = match Journal::load(self)? {
            Some(j) => j,
            None => Journal::start(self)?,
        };
        if let Some(ready) = j.prepared() {
            return Ok(ready);
        }
        if matches!(j.step, Step::Building | Step::Extracting | Step::Merging) {
            self.build(&mut j, (manager, verified))?;
        }
        if self.interactive() {
            return self.prepare_installer(&mut j);
        }
        self.prepare_direct(&mut j)
    }

    // 内容已在 Sealed 屏障验收。此处移交收据，正式改名前再核对封印，不重复读取大文件。
    fn prepare_direct(&self, j: &mut Journal) -> io::Result<Prepared> {
        if j.step != Step::Sealed {
            return Err(conflict("直装准备阶段"));
        }
        let root = j.mount(self)?;
        let (game, prefix) = self.pair(&root, j)?;
        self.entry(&game)?;
        disk::empty(&prefix)?;
        self.direct_index(j, (&game, &prefix))?;
        super::receipt::install(self, &root, j)?;
        j.advance(self, Step::DirectReady)?;
        Ok(Prepared::Direct)
    }

    // 正式根和缓存须同卷。
    // 向导额外写入量不可知，不把预检显示成空间承诺。
    pub(super) fn space(&self, bytes: u64) -> io::Result<()> {
        self.attached()?;
        let active = UserDirs::current()?.data_dir();
        let root = Root::open_dir(&active)?;
        // 传输器已按缓存卷扣除断点。
        // 解包前按正式目录所在卷重新查询，由 open 保证两端同卷。
        let cap = root.filesystem_space(Path::new("Game"))?;
        if !cap.has_enough_space(bytes) {
            return Err(io::Error::new(io::ErrorKind::StorageFull, "游戏解包空间不足"));
        }
        Ok(())
    }
}
