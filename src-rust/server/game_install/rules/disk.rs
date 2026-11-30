//! 备份按 SHA-256 寻址。
//! 所有正文写入都从固定目录描述符逐级打开目标。

use super::{invalid, optional};
use crate::server::{
    filesystem::{descriptor, write_at},
    game_install::{deploy, manifest},
    task_cache,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File, Permissions},
    io::{self, Seek, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Blob {
    pub sha: String,
    pub mode: u32,
}

fn fingerprint(file: &File) -> io::Result<Blob> {
    // 散列读取使用固定 FD，既有文件的权限与正文一同记录。
    let meta = file.metadata()?;
    let hash = crate::server::download::hash_span(file, 0..meta.len(), &|| false)?;
    Ok(Blob { sha: super::super::verification::hex(hash), mode: meta.permissions().mode() & 0o777 })
}

/// 仅备份时复制正文。复制时核对摘要，避免把另一次写入的内容归到旧 SHA 下。
pub(super) fn capture(game: &File, path: &str, store: Option<&File>) -> io::Result<Option<Blob>> {
    manifest::validate_path(path)?;
    let Some(mut file) = optional(deploy::regular(game, Path::new(path)))? else {
        return Ok(None);
    };
    let blob = fingerprint(&file)?;
    if let Some(store) = store {
        file.rewind()?;
        write_at(store, blob.sha.as_ref(), |out| copy_checked(&mut file, out, &blob.sha))?;
    }
    Ok(Some(blob))
}

fn copy_checked(src: &mut File, out: &mut File, sha: &str) -> io::Result<()> {
    // 发布目标是私有临时文件，完整校验后才可替换最终文件名。
    io::copy(src, out)?;
    out.rewind()?;
    if fingerprint(out)?.sha != sha {
        return Err(invalid("复制时文件摘要改变"));
    }
    Ok(())
}

// 回执中的摘要在用作备份文件名之前再次按固定宽度校验。
pub(super) fn open_blob(store: &File, blob: &Blob) -> io::Result<File> {
    if !manifest::hex(&blob.sha, 64) || blob.mode & !0o777 != 0 {
        return Err(invalid("风控回执中的文件凭据无效"));
    }
    deploy::regular(store, Path::new(&blob.sha))
}

pub(super) fn text_blob(store: &File, text: &str, mode: u32) -> io::Result<Blob> {
    let sha = super::super::verification::hex(Sha256::digest(text.as_bytes()));
    write_at(store, sha.as_ref(), |out| out.write_all(text.as_bytes()))?;
    Ok(Blob { sha, mode })
}

// 两个固定父目录内的改名保留 inode 和权限。
// 竞争者占用目标名称时内核拒绝覆盖。
pub(super) fn move_file(game: &File, from: &str, to: &str) -> io::Result<()> {
    use crate::server::game_install::transfer::parent_of;
    use rustix::fs::{RenameFlags, renameat_with};
    let source = parent_of(game, from, false)?;
    let destination = parent_of(game, to, true)?;
    let name = |p: &str| Path::new(p).file_name().map(OsStr::to_owned).ok_or_else(|| invalid("缺少文件名"));
    renameat_with(&source, name(from)?, &destination, name(to)?, RenameFlags::NOREPLACE)?;
    source.sync_all()?;
    destination.sync_all()
}

pub(super) fn publish((game, store): (&File, &File), path: &str, value: Option<&Blob>) -> io::Result<()> {
    manifest::validate_path(path)?;
    let dir = crate::server::game_install::transfer::parent_of(game, path, value.is_some())?;
    let path = Path::new(path);
    let name = path.file_name().and_then(OsStr::to_str).ok_or_else(|| invalid("缺少文件名"))?;
    let Some(blob) = value else {
        return task_cache::remove_at(&dir, name);
    };
    let mut original = open_blob(store, blob)?;
    write_at(&dir, name.as_ref(), |out| {
        copy_checked(&mut original, out, &blob.sha)?;
        out.set_permissions(Permissions::from_mode(blob.mode))
    })
}

/// 下载目标采用真实的私有临时路径；
/// 接收后再从固定目录验收，管理器仍可使用全局限速。
pub(super) fn download(
    manager: &crate::server::download::DownloadManager,
    store: &File,
    (url, size, sha): (&str, u64, &str),
) -> io::Result<Blob> {
    use crate::server::download::DownloadSpec;
    let dir = tempfile::Builder::new().prefix("ssmt4-rule-").tempdir()?;
    let mut spec = DownloadSpec::new(url, dir.path().join("payload"));
    spec.expected_length = Some(size);
    spec.sha256 = Some(crate::server::game_install::transfer::decode(sha)?);
    manager.download(spec).map_err(invalid)?;
    // 重新以普通文件打开下载结果，不将网络回执当成本地文件身份。
    let staged = File::open(dir.path())?;
    let data = capture(&staged, "payload", Some(store))?.ok_or_else(|| invalid("下载结果缺失"))?;
    if data.sha != sha {
        return Err(invalid("附加文件摘要不符"));
    }
    Ok(data)
}

// 只清扫由本模块产生的摘要叶文件。
// 日志未移除时原件始终保留供离线还原。
pub(super) fn clean(store: &File) -> io::Result<()> {
    for entry in fs::read_dir(descriptor(store))? {
        let name = entry?.file_name();
        if let Some(name) = name.to_str().filter(|s| manifest::hex(s, 64)) {
            task_cache::remove_at(store, name)?;
        }
    }
    Ok(())
}
