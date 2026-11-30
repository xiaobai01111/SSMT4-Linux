//! 冻结显示名称到单个 Linux 目录分量；工作目录、家族和版本都从固定的父句柄访问。

use rustix::fs::{Mode, OFlags, mkdirat, openat};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use std::{fs::File, io, os::unix::fs::MetadataExt};

const LIMIT: usize = 120;
const PREFIX: usize = LIMIT - 17;

// 通用打开接口也服务旧版 ID 和私有隔离目录，因此不套用新显示名的长度限制。
fn single(name: &str) -> io::Result<()> {
    if matches!(name, "" | "." | "..") || name.contains(['/', '\0']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "安装库路径不是单个目录名"));
    }
    Ok(())
}

/// 登记中的冻结路径不重新编码，但必须符合新布局的长度和可见性约束。
pub(super) fn frozen(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= LIMIT
        && !name.starts_with('.')
        && !name.bytes().any(|b| b.is_ascii_control() || matches!(b, b'/' | b'\\'))
}

/// 发布和卸载的相对分量都不得穿过链接或挂载，避免把外部树误认为本库的版本。
pub(super) fn open_dir(parent: &File, name: &str) -> io::Result<File> {
    single(name)?;
    local_dir(parent, name)
}

/// 顶层类别库本身可以单独挂载；跨卷发布交给原子 rename 明确报错并保留源。
pub(super) fn root_dir(parent: &File, name: &str) -> io::Result<File> {
    single(name)?;
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(openat(parent, name, flags, Mode::empty())?.into())
}

/// 暂存树和受管版本的子目录不能是绑定挂载；否则即使设备号相同也可能越界。
pub(super) fn local_dir(parent: &File, name: impl rustix::path::Arg) -> io::Result<File> {
    use rustix::fs::{ResolveFlags, openat2};
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(openat2(parent, name, flags, Mode::empty(), ResolveFlags::NO_XDEV | ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS)?.into())
}

pub(super) fn ensure(parent: &File, name: &str) -> io::Result<File> {
    single(name)?;
    // 即使 mkdir 遇到已存在的名字，也要重新按 FD 打开；链接或普通文件不算成功。
    match mkdirat(parent, name, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => (),
        Err(error) => return Err(error.into()),
    }
    let child = open_dir(parent, name)?;
    // 也重试上次掉电前可能未完成的父目录同步。
    parent.sync_all()?;
    Ok(child)
}

/// 身份只比较当前挂载下固定的文件对象，不充当永久安装 ID。
pub(super) fn identity(directory: &File) -> io::Result<[u8; 16]> {
    let meta = directory.metadata()?;
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&meta.dev().to_be_bytes());
    bytes[8..].copy_from_slice(&meta.ino().to_be_bytes());
    Ok(bytes)
}

/// 大小写折叠或绑定挂载可能让两个名字指向同一目录；不能在发布库中清理工作区。
pub(super) fn distinct(work: &File, published: &File) -> io::Result<()> {
    if identity(work)? == identity(published)? {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "组件目录指向同一位置，请检查文件系统大小写和挂载"));
    }
    Ok(())
}

// 十六进制直接写入同一字符串，不为每个转义字节分配临时格式化缓冲。
fn hex(text: &mut String, byte: u8, digits: &[u8; 16]) {
    text.push(char::from(digits[(byte >> 4) as usize]));
    text.push(char::from(digits[(byte & 15) as usize]));
}

// 分隔符 ~ 只能由分配器写入，不能由显示名伪造。开头的点不能生成隐藏目录。
fn push_char(text: &mut String, c: char) {
    let hidden = text.is_empty() && c == '.';
    if hidden || c.is_ascii_control() || matches!(c, '%' | '/' | '\\' | '~') {
        text.push('%');
        hex(text, c as u8, b"0123456789ABCDEF");
    } else {
        text.push(c);
    }
}

fn shortened(mut text: String, names: (&str, Option<&str>)) -> String {
    let mut hash = Sha256::new();
    hash.update(names.0);
    if let Some(id) = names.1 {
        // 0xff 不在任何 UTF-8 输入中，让冲突后缀与显示名拥有不同的摘要输入。
        hash.update([0xff]);
        hash.update(id);
    }
    // 上限以内的最长完整字符前缀不能把一个 %HH 拆开。
    let boundary = text.floor_char_boundary(PREFIX);
    text.truncate(boundary);
    if let Some(start) = text.rfind('%').filter(|p| boundary - p < 3) {
        text.truncate(start);
    }
    text.push('~');
    for &byte in &hash.finalize()[..8] {
        hex(&mut text, byte, b"0123456789abcdef");
    }
    text
}

// 超长输入只编码到足以判定截断的位置；摘要仍覆盖原始名称的全部 UTF-8 字节。
fn append(text: &mut String, piece: &str) -> bool {
    for c in piece.chars() {
        push_char(text, c);
        if text.len() > LIMIT {
            return false;
        }
    }
    true
}

/// 只为已登记冲突附加来源或附件标识；长名和普通名称均保持单分量。
pub(super) fn component(raw: &str, suffix: Option<&str>) -> io::Result<String> {
    if raw.is_empty() || suffix == Some("") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "安装目录名称不能为空"));
    }
    let capacity = raw.len().saturating_add(suffix.map_or(0, |s| s.len() + 1));
    let mut text = String::with_capacity(capacity.min(LIMIT));
    let fits = append(&mut text, raw)
        && suffix.is_none_or(|id| {
            text.push('~');
            append(&mut text, id)
        });
    if !fits {
        text = shortened(text, (raw, suffix));
    }
    single(&text)?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn encoding_preserves_display_names_without_accepting_paths() -> io::Result<()> {
        // 普通显示名不改写；只有分配器自己插入的 ~ 才有身份区分含义。
        assert_eq!(component("GE 中文-1.2+_β", None)?, "GE 中文-1.2+_β");
        assert_eq!(component("../%\\~\u{7f}\0", None)?, "%2E.%2F%25%5C%7E%7F%00");
        assert_eq!(component("a~b", None)?, "a%7Eb");
        assert_eq!(component("a", Some("b"))?, "a~b");
        assert!(component("", None).is_err());
        Ok(())
    }

    #[test]
    fn long_names_keep_whole_characters_and_distinct_hashes() -> io::Result<()> {
        // 超过上限一个字节才开始使用摘要，前缀相同的两个原名仍有不同路径。
        let exact = "界".repeat(40);
        assert_eq!(component(&exact, None)?, exact);
        let long = component(&format!("{exact}a"), None)?;
        // 已知 SHA-256 向量锁定磁盘格式，算法或大小写误变会导致升级后选错路径。
        let expected = format!("{}~3e16a28ae06b108e", "界".repeat(PREFIX / 3));
        assert_eq!(long, expected);
        assert_ne!(long, component(&format!("{exact}b"), None)?);
        let prefix = "a".repeat(PREFIX - 1);
        let escaped = component(&format!("{prefix}/{}", "/".repeat(30)), None)?;
        assert!(escaped.starts_with(&format!("{prefix}~")));
        Ok(())
    }

    #[test]
    fn fixed_handles_distinguish_real_roots_from_aliases() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let parent = File::open(tmp.path())?;
        let child = ensure(&parent, "Proton")?;
        distinct(&parent, &child)?;
        // 同对象的两个独立打开句柄不是两个根；安全校验也拒绝末级链接。
        let same = open_dir(&parent, "Proton")?;
        assert_eq!(distinct(&child, &same).err().map(|e| e.kind()), Some(io::ErrorKind::Unsupported));
        Ok(())
    }

    #[test]
    fn links_and_path_syntax_cannot_redirect_a_single_component() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let parent = File::open(tmp.path())?;
        ensure(&parent, "Proton")?;
        symlink("Proton", tmp.path().join("alias"))?;
        for name in ["", ".", "..", "Proton/", "alias", "/tmp", "Proton/../Proton"] {
            assert!(open_dir(&parent, name).is_err());
            assert!(ensure(&parent, name).is_err());
        }
        Ok(())
    }
}
