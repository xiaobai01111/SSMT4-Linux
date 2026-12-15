//! 首次安装和从旧布局迁移时选取模板。已有来源只在命中已发行的旧原文时升级。

use super::{
    disk::Disk,
    invalid,
    manifest::{self, INDEX},
};
use crate::server::resource_version::ResourceVersion;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub(super) const BUNDLE: &str = "resource";
// 旧安装器可能只复制了最后一版内嵌索引；保留身份，不再分发其原文。
const LAST_EMBEDDED_INDEX: &str = "8a61e84eee5ba18db54e05eb69f5b487894e1a599fca9b0680f37a547d297ee0";
// 历史提交 1447b83 曾随包发布这份仅启用 version 的总索引。
const OLD_INDEX: &str = "83d8ef9ba604635d5eead73f98eb592264edf0e0145c6a9a1cdbd4ea141a5bb2";
// 两个旧 Proton 模板沿用原有按字节数和完整摘要识别的迁移约定。
const OLD_PROTON: &[(usize, &str)] = &[
    (404, "cbdb8339a257b7e16e1f3fcdf547703946c186e88b9c18fc36156a803933ebba"),
    (1544, "3f53df997626cac53dc5e948de00a71b5765cbc70ba13cb96db6f6a88b752491"),
];

pub(in crate::server) fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn legacy_index(bytes: &[u8]) -> bool {
    legacy_digest(&digest(bytes))
}

fn legacy_digest(hash: &str) -> bool {
    // 已发行的首版 files 索引也可在尚未建账时从分发模板接续。
    matches!(hash, OLD_INDEX | "4017c7e833c5c4cbb8e439e3ee0ad342967672fbbb8472f2bfdd4b3958aaf0ad")
}

fn legacy_child(path: &str, bytes: &[u8]) -> bool {
    // 同样大小的用户自定义来源也必须保留，计算摘要前先筛掉无关模板。
    path == "Proton/sources.toml" && OLD_PROTON.iter().any(|(size, expected)| bytes.len() == *size && digest(bytes) == *expected)
}

pub(super) fn files(bundle: &Path) -> io::Result<Vec<String>> {
    // 只有旧索引未列出 files 时才枚举分发树；扫描结果仍受子清单命名规则约束。
    match crate::distribution::manifests(bundle) {
        Ok(paths) => Ok(manifest::discovered(paths.iter().map(String::as_str))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

pub(super) fn initial_index(disk: &Disk, bundle: &Path) -> io::Result<Option<Vec<u8>>> {
    let shipped = load(bundle, INDEX)?;
    let Some(active) = disk.read_bytes(INDEX)? else {
        return Ok(shipped);
    };
    // 安装器已预置总索引时直接核验子清单，不用新版覆盖原文。
    if shipped.as_deref() == Some(active.as_slice()) {
        return Ok(Some(active));
    }
    let hash = digest(&active);
    if hash == LAST_EMBEDDED_INDEX {
        return Ok(Some(active));
    }
    if !legacy_digest(&hash) {
        return Err(invalid("已有未知来源的总索引，但缺少账本与初始化记录"));
    }
    // 没有分发树时，认可的历史索引仍可用来核验原地保留的清单。
    let Some(next) = shipped else {
        return Ok(Some(active));
    };
    if manifest::header_version(&next)? < manifest::header_version(&active)? {
        return Err(invalid("分发模板的版本低于历史活动总索引"));
    }
    Ok(Some(next))
}

pub(super) fn load(bundle: &Path, path: &str) -> io::Result<Option<Vec<u8>>> {
    if path != INDEX {
        manifest::child_id(path)?;
    }
    let source = bundle.join(path);
    let mut options = File::options();
    // 必须先以非阻塞模式打开，才能在遇到命名管道时执行下面的文件类型检查。
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let opened = options.read(true).open(source);
    let file = match opened {
        // 权限、链接等错误必须反馈；只有文件不存在才表示没有分发内容。
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    if !file.metadata()?.is_file() {
        return Err(invalid(format!("分发模板 {path} 必须为普通文件")));
    }
    let mut bytes = Vec::new();
    // 文件增长也不能使一次初始化占用无界内存。
    file.take(manifest::FULL_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    manifest::check_size(&bytes)?;
    Ok(Some(bytes))
}

pub(super) fn prepare_child(disk: &Disk, bundle: &Path, path: &str) -> io::Result<ResourceVersion> {
    // 已有活动清单优先，安装期间断电后重试也使用这条分支。
    let existing = disk.read_bytes(path)?;
    if let Some(bytes) = &existing
        && !legacy_child(path, bytes)
    {
        return manifest::validate_local(path, bytes);
    }
    let Some(candidate) = load(bundle, path)? else {
        return match existing {
            Some(bytes) => manifest::validate_local(path, &bytes),
            None => Err(io::Error::new(io::ErrorKind::NotFound, format!("缺少分发清单 {path}"))),
        };
    };
    // 来自分发树的字节通过发布端校验后，才可替换活动文件。
    let version = manifest::validate_remote(path, &candidate)?;
    // 对已识别模板也禁止把本地较高的清单版本降级。
    if let Some(bytes) = existing
        && manifest::header_version(&bytes)? > version
    {
        return manifest::validate_local(path, &bytes);
    }
    disk.replace(path, &candidate)?;
    Ok(version)
}
