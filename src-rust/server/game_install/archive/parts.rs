//! ZIP 中央目录和 7z 结束头都可能跨越分卷；向所有读取方提供同一条可寻址字节流。

use super::{Volume, invalid};
use std::{
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::FileExt,
};
// 克隆只复制游标，FD 和尾部索引借自调用者；预读目录不打乱真正的解码位置。
#[derive(Clone)]
pub(super) struct Parts<'a> {
    volumes: &'a [Volume],
    ends: &'a [u64],
    pub length: u64,
    position: u64,
}

impl<'a> Parts<'a> {
    pub fn new(volumes: &'a [Volume], ends: &'a [u64]) -> Self {
        // 冻结总长限制逻辑 EOF，本适配器不得以实际文件缩短后的长度结束。
        Self { volumes, ends, length: ends.last().copied().unwrap_or(0), position: 0 }
    }

    // 跨卷的小头部也允许任意切分，read_exact 会继续读下一卷。
    pub fn at(&self, position: u64, bytes: &mut [u8]) -> io::Result<()> {
        let mut reader = self.clone();
        reader.position = position;
        reader.read_exact(bytes)
    }

    fn read_part(&self, bytes: &mut [u8]) -> io::Result<usize> {
        // 只有逻辑末尾和空缓冲能正常返回零，卷内提前读空会报告截断。
        if bytes.is_empty() || self.position >= self.length {
            return Ok(0);
        }
        // end 属于下一卷；二分找出首个严格大于当前位置的结束偏移。
        let index = self.ends.partition_point(|&end| end <= self.position);
        let part = &self.volumes[index];
        let remaining = self.ends[index] - self.position;
        // 一次预读只消费一个卷，跨卷拼接使用 Read::read_exact 的既有短读处理。
        let count = remaining.min(bytes.len() as u64) as usize;
        // 用卷内偏移读取，不移动共享文件描述符的内核游标。
        let result = part.file.read_at(&mut bytes[..count], part.length - remaining);
        let n = result.map_err(|e| io::Error::new(e.kind(), format!("读取卷 {}：{e}", part.name)))?;
        if n == 0 {
            return Err(invalid(format!("分卷被截断：{}", part.name)));
        }
        Ok(n)
    }
}

impl Read for Parts<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        // 只有成功读取的字节推进游标，调用方可以在 I/O 错误后重新尝试。
        let n = self.read_part(bytes)?;
        self.position += n as u64;
        Ok(n)
    }
}

impl Seek for Parts<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        // 无符号相对加法防止负偏移绕回大地址，失败时不改变游标。
        let position = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.position.checked_add_signed(n),
            SeekFrom::End(n) => self.length.checked_add_signed(n),
        }
        .filter(|&n| n <= self.length)
        .ok_or_else(|| invalid("分卷定位越界"))?;
        self.position = position;
        Ok(position)
    }
}

#[cfg(test)]
mod tests {
    use super::{Parts, Read, Seek, SeekFrom, Volume};
    use crate::server::game_install::archive::boundaries;
    use std::{
        fs::{self, File},
        io,
        path::Path,
    };
    use tempfile::tempdir;

    fn media(dir: &Path, name: &str, body: &[u8]) -> io::Result<Volume> {
        // 使用真正的预读系统调用；内存游标无法模拟短读、截断与实际文件错误。
        let path = dir.join(name);
        let written = fs::write(&path, body);
        written?;
        let file = File::open(path)?;
        Ok(Volume { file, length: body.len() as u64, name: name.into() })
    }

    #[test]
    fn short_reads_stop_at_each_volume_and_eof() -> io::Result<()> {
        let dir = tempdir()?;
        let volumes = [media(dir.path(), "first", b"abc")?, media(dir.path(), "last", b"defg")?];
        let ends = boundaries(&volumes)?;
        let mut stream = Parts::new(&volumes, &ends);
        // 空缓冲读取应成功且不移动游标，后续短读仍从首卷首字节开始。
        let empty = stream.read(&mut [])?;
        assert_eq!(empty, 0);
        let mut bytes = [0; 5];
        let first = stream.read(&mut bytes)?;
        assert_eq!(&bytes[..first], b"abc");
        assert_eq!(stream.stream_position()?, 3);
        // 调用方用 read_exact 拼接多卷；单次 read 不跨越当前 FD 的尾部。
        let next = stream.read(&mut bytes)?;
        assert_eq!(&bytes[..next], b"defg");
        let eof = stream.read(&mut bytes)?;
        assert_eq!(eof, 0);
        assert_eq!(stream.stream_position()?, 7);
        Ok(())
    }

    #[test]
    fn probing_across_an_empty_volume_does_not_consume_the_live_cursor() -> io::Result<()> {
        let dir = tempdir()?;
        let volumes = [media(dir.path(), "left", b"ab")?, media(dir.path(), "empty", b"")?, media(dir.path(), "right", b"cd")?];
        // 公共入口拒绝空卷；单独验证低层适配器遇到重复尾部偏移仍能跳过空 FD。
        assert!(boundaries(&volumes).is_err());
        let mut stream = Parts::new(&volumes, &[2, 2, 4]);
        let mut byte = [0; 1];
        let first = stream.read(&mut byte)?;
        assert_eq!((first, byte), (1, *b"a"));
        let mut probe = [0; 3];
        stream.at(1, &mut probe)?;
        assert_eq!(&probe, b"bcd");
        // 完整流消费仍应从预读前的位置开始，并在空卷处继续而不是返回 EOF。
        let mut tail = Vec::new();
        stream.read_to_end(&mut tail)?;
        assert_eq!(tail, b"bcd");
        Ok(())
    }

    #[test]
    fn out_of_range_seek_preserves_the_previous_offset() -> io::Result<()> {
        let dir = tempdir()?;
        let volumes = [media(dir.path(), "volume", b"abcdef")?];
        let ends = boundaries(&volumes)?;
        let mut stream = Parts::new(&volumes, &ends);
        assert_eq!(stream.seek(SeekFrom::End(-2))?, 4);
        // 正向越界和相对量下溢都必须保留此前位置。
        for invalid in [SeekFrom::Start(7), SeekFrom::Current(i64::MIN)] {
            let failure = stream.seek(invalid).unwrap_err();
            assert_eq!(failure.kind(), io::ErrorKind::InvalidData);
            assert_eq!(stream.stream_position()?, 4);
        }
        let mut tail = [0; 2];
        let read = stream.read(&mut tail)?;
        assert_eq!((read, tail), (2, *b"ef"));
        Ok(())
    }

    #[test]
    fn truncation_after_validation_reports_the_volume_without_advancing() -> io::Result<()> {
        let dir = tempdir()?;
        let volumes = [media(dir.path(), "trimmed", b"abc")?];
        let ends = boundaries(&volumes)?;
        let path = dir.path().join("trimmed");
        let writable = File::options().write(true).open(&path)?;
        // 改短已经打开的同一 inode，模拟验证与读入之间的实际文件变化。
        writable.set_len(1)?;
        let mut stream = Parts::new(&volumes, &ends);
        let mut bytes = [0; 3];
        let first = stream.read(&mut bytes)?;
        assert_eq!(&bytes[..first], b"a");
        // 此处逻辑上尚未到 EOF；短卷不能被默默交付给归档解码器。
        let failure = stream.read(&mut bytes).unwrap_err();
        assert_eq!(failure.kind(), io::ErrorKind::InvalidData);
        assert!(failure.to_string().contains("trimmed"));
        assert_eq!(stream.stream_position()?, 1);
        // 复原原 inode，证明重试仍从截断处开始。
        let restored = fs::write(path, b"abc");
        restored?;
        let resumed = stream.read(&mut bytes)?;
        assert_eq!(&bytes[..resumed], b"bc");
        Ok(())
    }

    #[test]
    fn pread_failure_keeps_the_cursor_at_the_offending_volume() -> io::Result<()> {
        let dir = tempdir()?;
        let file = File::open(dir.path())?;
        // 直接把目录 FD 交给内部适配器以触发内核 pread 错误；公开校验会提前挡住此输入。
        let volumes = [media(dir.path(), "readable", b"ab")?, Volume { file, length: 4, name: "unreadable-volume".into() }];
        let mut stream = Parts::new(&volumes, &[2, 6]);
        let mut prefix = [0; 2];
        stream.read_exact(&mut prefix)?;
        assert_eq!(&prefix, b"ab");
        let failure = stream.read(&mut [0; 1]).unwrap_err();
        assert_eq!(failure.kind(), io::ErrorKind::IsADirectory);
        assert!(failure.to_string().contains("unreadable-volume"));
        assert_eq!(stream.stream_position()?, 2);
        Ok(())
    }
}
