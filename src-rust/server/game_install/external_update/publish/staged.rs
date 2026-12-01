//! 跨卷来源逐个复制进私有槽；只有本卷上验收、同步后的文件可以交给改名。

use super::{Pinned, Publication, invalid, regular};
use crate::server::filesystem::descriptor;
use rustix::fs::{Mode, OFlags, openat};
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, Read},
    os::unix::fs::PermissionsExt,
};

impl Publication<'_> {
    pub(super) fn stage(&self, source: &File) -> io::Result<Pinned> {
        let mode = self.change.preimage.as_ref().map_or(0o600, |before| before.stamp.mode & 0o777);
        let mut output = match regular(&self.slots.dir, &self.after)? {
            Some((file, stamp)) if self.target.matches(&file, stamp)? => {
                // 崩溃可能在 chmod 或 fsync 前，只复用已经正确的字节，不复用未确认的权限或同步状态。
                return seal(file, mode);
            }
            Some((file, _)) => {
                // 槽名先于写入持久存在；中断后只重写已固定的应用暂存 inode。
                let reopened = OpenOptions::new().read(true).write(true).truncate(true).open(descriptor(&file));
                reopened.map_err(|error| super::at(&self.after, error))?
            }
            None => self.create_output()?,
        };
        self.copy(source, &mut output)?;
        seal(output, mode)
    }

    fn create_output(&self) -> io::Result<File> {
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let file = openat(&self.slots.dir, self.after.as_str(), flags, Mode::RUSR | Mode::WUSR)?;
        Ok(file.into())
    }

    fn copy(&self, source: &File, output: &mut File) -> io::Result<()> {
        if source.metadata()?.len() != self.target.size {
            return Err(invalid("暂存来源长度与冻结目标不符"));
        }
        // 从固定句柄独立打开，媒体层已经读到文件尾也不会影响完整复制。
        let mut input = File::open(descriptor(source))?.take(self.target.size);
        io::copy(&mut input, output)?;
        let stamp = super::Stamp::capture(output)?;
        if !self.target.matches(output, stamp)? {
            return Err(invalid("暂存输出与冻结目标不符"));
        }
        Ok(())
    }
}

fn seal(file: File, mode: u32) -> io::Result<Pinned> {
    // 保留既有可执行位但不复制 setuid 等特殊位；新文件默认仅所有者可写。
    file.set_permissions(Permissions::from_mode(mode))?;
    file.sync_all()?;
    let stamp = super::Stamp::capture(&file)?;
    Ok((file, stamp))
}
