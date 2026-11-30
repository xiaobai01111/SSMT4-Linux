//! 候选目录盘点只查看部署凭据认可的缓存名，正式安装根仅用于核对身份。

use super::{
    CANDIDATE, conflict,
    disk::{self, Slot},
    journal::{JOURNAL, Journal, Step, UNPACKED},
    seal,
};
use crate::server::{
    filesystem::open_existing,
    game_install::{installer, layout::MEDIA, manifest::Plan},
    task_cache,
};
use std::{
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
};

pub(in crate::server::game_install) struct CacheDeployment {
    pub file: File,
    journal: Journal,
    games: File,
}

impl CacheDeployment {
    pub fn load((root, task): (&Path, &File), scope: (i64, &str)) -> io::Result<Option<Self>> {
        let Some(file) = task_cache::open_record(task, JOURNAL.as_ref())? else {
            return Ok(None);
        };
        let journal: Journal = serde_json::from_reader(BufReader::new(&file))?;
        let games = existing_games(root)?;
        journal.check_owner(scope, (task, &games))?;
        Ok(Some(Self { file, journal, games }))
    }

    pub fn media(&self, task: &File) -> io::Result<Option<File>> {
        disk::optional(disk::checked((task, MEDIA), self.journal.media))
    }

    // V5 可有原发布收据却没有独立基线；只允许归档，不由此授予介质删除权。
    pub fn has_publication_receipt(&self) -> bool {
        self.journal.prepared().is_some() && self.journal.receipt.is_some()
    }

    // 成功的部署必须已准备发布并落下独立基线，旧安装的授权不依赖重新生成的索引。
    pub fn published_digest(&self) -> Option<&str> {
        self.journal.prepared()?;
        self.journal.receipt.as_ref()?;
        self.journal.integrity.as_ref().map(|base| base.digest.as_str())
    }

    // 新版索引留在任务缓存；旧版已改名到正式根，绝不在此追踪它的去向。
    pub fn staged_index(&self, task: &File) -> io::Result<Option<(&str, File)>> {
        let Some(index) = &self.journal.integrity else {
            return Ok(None);
        };
        let file = disk::optional(index.staged.staged_file(task))?;
        Ok(file.map(|f| (index.staged.initial.as_str(), f)))
    }

    // 向导确认凭据同时绑定四个目录，不能仅凭同计划的摘要认领别的任务日志。
    pub fn wizard_roots(&self) -> [[u8; 16]; 4] {
        let j = &self.journal;
        [j.unpacked.as_ref().map_or(j.media, |slot| slot.inode), j.candidate.inode, j.prefix, j.game]
    }

    // 先持久登记而后改名回执，最后写 DirectReady。
    // 任一后半程中断都需原任务重放。
    pub(crate) fn direct_publication_pending(&self) -> bool {
        self.journal.step == Step::DirectReady || (self.journal.step == Step::Sealed && self.journal.receipt.is_some())
    }

    // 已发布的根仅用于验证原向导绑定，
    // 不把本体或独立 Prefix 交给缓存扫描器。
    pub fn unpacked_setup(&self, task: &File, (id, sha, plan): (i64, &str, &Plan)) -> io::Result<Option<(PathBuf, File)>> {
        let Some(slot) = &self.journal.unpacked else {
            return Ok(None);
        };
        let Some((name, media)) = locate(task, UNPACKED, slot)? else {
            return Ok(None);
        };
        let final_root = disk::checked((&self.games, &id.to_string()), self.journal.candidate.inode);
        let Some(final_root) = disk::optional(final_root)? else {
            return Ok(None);
        };
        let proof = installer::cache_setup(task, (sha, plan), (&media, &final_root))?;
        Ok(proof.map(|(path, file)| (Path::new(name).join(path), file)))
    }

    pub fn visit_trees(&self, (task, folder): (&File, &str), mut visit: impl FnMut(PathBuf, &File) -> io::Result<()>) -> io::Result<()> {
        if let Some((name, root)) = locate(task, CANDIDATE, &self.journal.candidate)?
            && let Some(game) = disk::optional(disk::checked((&root, folder), self.journal.game))?
        {
            // 只计量候选游戏子树。Prefix 和正式目录均不作为缓存对象返回。
            visit_tree(&game, &Path::new(name).join(folder), &mut visit)?;
        }
        if let Some(slot) = &self.journal.unpacked
            && let Some((name, root)) = locate(task, UNPACKED, slot)?
        {
            visit_tree(&root, Path::new(name), &mut visit)?;
        }
        Ok(())
    }
}

// 部署结算中的 Game 必须已经存在。盘点不得顺手创建一棵替代目录。
fn existing_games(cache: &Path) -> io::Result<File> {
    let data = cache.parent().ok_or_else(|| conflict("缺少主数据根"))?;
    task_cache::local_child(&open_existing(data)?, "Game".as_ref())
}

// 随机名和标准名可出现在改名前后；二者同时存在时保留现场并上报冲突。
fn locate<'a>(task: &File, name: &'a str, slot: &'a Slot) -> io::Result<Option<(&'a str, File)>> {
    disk::staged_name(disk::STAGE, &slot.initial)?;
    let stage = disk::optional(disk::checked((task, &slot.initial), slot.inode))?;
    let placed = disk::optional(disk::checked((task, name), slot.inode))?;
    match (stage, placed) {
        (Some(_), Some(_)) => Err(conflict(name)),
        (Some(file), None) => Ok(Some((&slot.initial, file))),
        (None, Some(file)) => Ok(Some((name, file))),
        (None, None) => Ok(None),
    }
}

fn visit_tree(root: &File, base: &Path, mut visit: impl FnMut(PathBuf, &File) -> io::Result<()>) -> io::Result<()> {
    // 沿用发布封印的同卷、普通文件及单链接检查。
    // 盘点分支从不执行同步或生成基线。
    seal::inspect(root, false, |path, file, _| visit(base.join(path), file))?;
    Ok(())
}
