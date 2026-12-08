//! 目录逐级限制在本卷内；独占发布只交换一个文件，原件留在同卷私有目录。
use super::super::{installs::disk_identity, invalid, objects::digest, plan::ReadOnly};
use crate::server::{
    filesystem::{FileMark, descriptor, leaf_mark, remove_held_dir, write_new_at},
    resource_updater::game::{RECOVERY_FILE_LIMIT, RecoveryFile},
    task_cache::{child, local_child, open_record},
};
use rustix::fs::{RenameFlags, renameat_with};
use std::{
    ffi::OsStr,
    fs::{File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
};

const ORIGINAL: &str = "original";

// 多读一字节来识别增长后的越限；解析只决定能否归档，不改变正文。
pub(super) fn settings(file: impl Read, declaration: &RecoveryFile) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(RECOVERY_FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > RECOVERY_FILE_LIMIT {
        return Err(invalid("游戏设置文件超过读取限额"));
    }
    declaration.validate_bytes(&bytes)?;
    Ok(bytes)
}

pub(super) struct Current {
    pub file: File,
    pub digest: String,
    // 执行期间的印记还包括挂载 ID；持久见证改用不会随同卷重挂而变化的身份。
    // 同一进程重新打开公开名称时则必须逐字段比对，不能把换挂载当作原件。
    mark: FileMark,
}

fn current_file(parent: &File, leaf: &OsStr, declaration: &RecoveryFile) -> io::Result<Option<Current>> {
    // 已有的日志读取器同时排除软链接、硬链接和其他用户可写对象。
    let Some(file) = open_record(parent, leaf)? else { return Ok(None) };
    if file.metadata()?.mode() & 0o111 != 0 {
        return Err(invalid("可执行文件不属于游戏设置"));
    }
    let mark = FileMark::capture(&file)?;
    let bytes = settings(&file, declaration)?;
    // 读完后也检查原名，避免把正在保存或已被换出的文件当成现场。
    if leaf_mark(parent, leaf)?.as_ref() != Some(&mark) {
        return Err(changed());
    }
    Ok(Some(Current { file, digest: digest(&bytes), mark }))
}

pub(super) struct Target<'a> {
    anchor: File,
    missing: Option<&'a str>,
    leaf: &'a OsStr,
}

fn changed() -> io::Error {
    invalid("现场游戏设置已改变，请重新校验并选择；原件未被删除")
}

impl<'a> Target<'a> {
    // 调用方只能传入与当前交付声明一致的路径；这里逐级验证实际目录对象。
    pub fn locate(root: &File, path: &'a str) -> io::Result<Self> {
        let (path, leaf) = path.rsplit_once('/').unwrap_or(("", path));
        let leaf = OsStr::new(leaf);
        let mut anchor = root.try_clone()?;
        let mut rest = path;
        while !rest.is_empty() {
            let (part, tail) = rest.split_once('/').unwrap_or((rest, ""));
            anchor = match local_child(&anchor, OsStr::new(part)) {
                Ok(child) => child,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self { anchor, missing: Some(rest), leaf }),
                Err(error) => return Err(error),
            };
            rest = tail;
        }
        Ok(Self { anchor, missing: None, leaf })
    }

    pub fn check_writable(&self) -> io::Result<()> {
        ReadOnly::Target.check(&self.anchor)
    }

    pub fn current(&self, declaration: &RecoveryFile) -> io::Result<Option<Current>> {
        if self.missing.is_some() {
            return Ok(None);
        }
        current_file(&self.anchor, self.leaf, declaration)
    }

    pub fn witness(&self, current: Option<&Current>) -> io::Result<String> {
        // 丢失的叶子仍保留最近现存父目录身份；新挂载或同名替换必须重新确认。
        let file = current.map(|c| -> io::Result<_> { Ok((disk_identity(&c.file)?, c.mark.changed, &c.digest)) }).transpose()?;
        let state = (disk_identity(&self.anchor)?, self.missing, file);
        Ok(digest(&serde_json::to_vec(&state)?))
    }

    // 连同缺失父目录在私有区构建。只有正文全部落盘后才发布第一个缺失目录。
    fn stage(&self, private: &File, bytes: &[u8]) -> io::Result<(&OsStr, &OsStr)> {
        let Some(missing) = self.missing else {
            let original = OsStr::new(ORIGINAL);
            write_new_at(private, original, |output| output.write_all(bytes))?;
            return Ok((original, self.leaf));
        };
        let (name, tail) = missing.split_once('/').unwrap_or((missing, ""));
        let mut directory = child(private, OsStr::new(name))?;
        for part in tail.split('/').filter(|part| !part.is_empty()) {
            directory = child(&directory, OsStr::new(part))?;
        }
        write_new_at(&directory, self.leaf, |output| output.write_all(bytes))?;
        Ok((OsStr::new(name), OsStr::new(name)))
    }

    pub fn publish(
        self,
        (declaration, bytes): (&RecoveryFile, &[u8]),
        expected: Option<&Current>,
        reopen_root: impl FnOnce() -> io::Result<File>,
    ) -> io::Result<()> {
        let parent = &self.anchor;
        // 不递归清理暂存路径：保全目录被换绑时不能碰不属于本步骤的正文。
        let archive = tempfile::Builder::new()
            .prefix(".ssmt4-recovery-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(descriptor(parent))?
            .keep();
        let name = archive.file_name().ok_or_else(changed)?;
        let private = local_child(parent, name)?;
        let (staged, destination) = self.stage(&private, bytes)?;
        self.confirm((declaration, expected), &reopen_root()?)?;
        match expected {
            Some(current) => replace((parent, self.leaf), &private, (declaration, current)),
            None => {
                // 缺失路径只发布一次；并发创建的叶子或目录都保持原样。
                renameat_with(&private, staged, parent, destination, RenameFlags::NOREPLACE)?;
                remove_held_dir(parent, name, &private)?;
                parent.sync_all()
            }
        }
    }

    fn confirm(&self, (declaration, expected): (&RecoveryFile, Option<&Current>), root: &File) -> io::Result<()> {
        // 固定的旧句柄保证不发生重定向；重新沿活动路径打开则拒绝已被移走的父目录。
        let active = Target::locate(root, &declaration.path)?;
        if active.missing != self.missing || disk_identity(&active.anchor)? != disk_identity(&self.anchor)? {
            return Err(changed());
        }
        let found = active.current(declaration)?;
        let known = found.as_ref().map(Current::state) == expected.map(Current::state);
        known.then_some(()).ok_or_else(changed)
    }
}

impl Current {
    fn state(&self) -> (&FileMark, &str) {
        (&self.mark, &self.digest)
    }

    fn verify_moved(&self, private: &File, declaration: &RecoveryFile) -> io::Result<()> {
        // 交换会更新 ctime；其他属性与读回的原字节都须与确认时一致。
        let moved = current_file(private, OsStr::new(ORIGINAL), declaration)?.ok_or_else(changed)?;
        if self.mark.after_rename(&moved.mark) && moved.digest == self.digest {
            return Ok(());
        }
        Err(changed())
    }
}

fn replace((parent, leaf): (&File, &OsStr), private: &File, (declaration, expected): (&RecoveryFile, &Current)) -> io::Result<()> {
    let stage = leaf_mark(private, OsStr::new(ORIGINAL))?.ok_or_else(changed)?;
    // 原件与已同步的设置同时交换，避免崩溃后只剩下缺失的活动名称。
    renameat_with(private, ORIGINAL, parent, leaf, RenameFlags::EXCHANGE)?;
    let observed = expected.verify_moved(private, declaration);
    if let Err(error) = observed {
        // 未确认的第三态回到原名。若再次被其他写者换名，则保存双方并停止。
        if leaf_mark(parent, leaf)?.is_some_and(|now| stage.after_rename(&now)) {
            renameat_with(private, ORIGINAL, parent, leaf, RenameFlags::EXCHANGE)?;
        }
        private.sync_all()?;
        parent.sync_all()?;
        return Err(error);
    }
    // 原名与保全副本在不同父目录内，回读前必须同步两边。
    private.sync_all()?;
    parent.sync_all()
}
