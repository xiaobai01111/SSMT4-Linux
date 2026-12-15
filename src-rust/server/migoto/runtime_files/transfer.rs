//! 仅供宿主在自己的临时目录中发布已核验的清单成员。公开的文件查询只返回元数据。
use super::*;
use crate::server::{
    download::hash_span,
    filesystem::{open_child, open_existing},
};
use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt, path::Component};

fn changed() -> io::Error {
    invalid("运行时文件在暂存时发生变化或 SHA-256 不匹配。")
}

// 成员名由宿主生成。每次只打开一个正常目录名，不能借绝对路径或链接离开暂存树。
fn destination(folder: &File, relative: &Path) -> io::Result<File> {
    let mut parent = folder.try_clone()?;
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else { return Err(changed()) };
        if parts.peek().is_none() {
            // 以 0400 独占创建，持有唯一可写文件描述符直到摘要复核完成。
            return OpenOptions::new().create_new(true).read(true).write(true).mode(0o400).open(descriptor(&parent).join(name));
        }
        parent = open_child(&parent, Path::new(name))?;
    }
    Err(changed())
}

fn copy(input: &File, output: &mut File, size: u64) -> io::Result<()> {
    // 对短读和读取期间增长都立即失败，不允许外部文件持续增长耗尽暂存盘。
    let mut source = input.take(size.saturating_add(1));
    if io::copy(&mut source, output)? != size {
        return Err(changed());
    }
    Ok(())
}

pub(crate) fn copy_bridge(source: &Path, directory: &Path) -> io::Result<()> {
    let file = open(source, NO_BRIDGE)?;
    let mut target = destination(&open_existing(directory)?, Path::new("ssmt4-bridge.exe"))?;
    copy(&file, &mut target, file.metadata()?.len())
}

fn publish(folder: &File, member: Member) -> io::Result<()> {
    let input = regular(&member.path, ResolveFlags::empty()).map_err(|_| changed())?;
    if input.metadata()?.len() != member.size {
        return Err(changed());
    }
    let mut output = destination(folder, Path::new(&member.target))?;
    copy(&input, &mut output, member.size)?;
    // 复核真正交给运行库的字节，不能使用检查源文件时的旧摘要替代。
    let digest = hash_span(&output, 0..member.size, &|| false)?;
    if crate::checksum::hex(digest) != member.sha256 {
        return Err(changed());
    }
    Ok(())
}

pub(crate) fn stage(kind: &str, input: &Value, directory: &Path) -> io::Result<()> {
    let mut result = query(kind, input)?;
    let members = if kind == "addon" { result["files"].take() } else { result };
    let parent = open_existing(directory)?;
    // 只有内部调用能确定目录，成员与查询参数中均不接受发布位置。
    for member in serde_json::from_value::<Vec<Member>>(members)? {
        publish(&parent, member)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn transfer_rejects_replaced_member_and_existing_destination() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.dll");
        let parent = open_existing(dir.path())?;
        let digest = crate::checksum::hex(Sha256::digest(b"release"));
        let member = |target: &str| Member { path: source.clone(), target: target.into(), size: 7, sha256: digest.clone() };
        // 检查后的同长度替换必须在交付前拦下。
        fs::write(&source, b"altered")?;
        assert!(publish(&parent, member("d3d12.dll")).unwrap_err().to_string().contains("SHA-256"));
        fs::write(source.as_path(), b"release")?;
        let occupied = dir.path().join("occupied.dll");
        fs::write(&occupied, b"retained")?;
        assert_eq!(publish(&parent, member("occupied.dll")).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(occupied)?, "retained");
        // 即使在宿主内部误用了非成员名，也不得走出私有目录。
        assert!(publish(&parent, member("../other.dll")).is_err());
        Ok(())
    }
}
