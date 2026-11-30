//! 版本发布是同一目录中的无覆盖改名；暂存过程和部署都不会修改已发布版本。
//! 离线只复用本盘收据，不缓存远端列表，也不代替部署时的签名校验。

use super::{LIBRARY, MANIFEST, MANIFEST_LIMIT, PackagePlan, REQUEST_LIMIT, Version, archive, invalid, valid_tag};
use crate::server::{
    filesystem::{descriptor, open_existing},
    task_cache::{child, local_child, open_record, save},
};
use rustix::{
    fs::{RenameFlags, renameat_with},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, BufReader, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

const LOCATION: [&str; 2] = ["3DMigoto", "packages"];
const FILES: &str = "files";
const RECEIPT: &str = "receipt.json";

// 收据在正文目录外，归档不能自行写入已完成标记。
#[derive(Deserialize, Serialize)]
struct Receipt<S> {
    source: S,
    version: Version<S>,
}

fn source_dir(data: &File, source: &str, descend: fn(&File, &OsStr) -> io::Result<File>) -> io::Result<File> {
    // 与任务树使用同一描述符约束，不经符号链接/挂载别名定位缓存。
    let root = descend(data, LOCATION[0].as_ref())?;
    let packages = descend(&root, LOCATION[1].as_ref())?;
    // 每个来源独占一层，同名发行标签不能跨来源复用。
    descend(&packages, source.as_ref())
}

// 离线查询不能为从未下载的来源创建缓存目录。
fn existing(data: &Path, source: &str) -> io::Result<File> {
    source_dir(&open_existing(data)?, source, local_child)
}

fn missing() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "没有下载此 3DMigoto 发行版本。")
}

// 缺失是缓存未命中；损坏的收据、权限和磁盘错误则必须上报。
fn absent_as_none<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn cached(parent: &File, source: &str, version: &str) -> io::Result<Version> {
    let directory = local_child(parent, version.as_ref())?;
    let file = open_record(&directory, RECEIPT.as_ref())?.ok_or_else(missing)?;
    // 收据不是上游正文；不解析体积不受控的本地条目。
    if file.metadata()?.len() > REQUEST_LIMIT {
        return Err(invalid("3DMigoto 下载收据超过 4 KiB。"));
    }
    let receipt: Receipt<String> = serde_json::from_reader(BufReader::new(file.take(REQUEST_LIMIT)))?;
    // 不接受从其他来源或标签下复制过来的收据。
    if receipt.source != source || receipt.version.version != version {
        return Err(invalid("3DMigoto 缓存收据与发行版本不符。"));
    }
    // 即使不要求签名清单，正文也必须是独立且归属明确的目录。
    let payload = local_child(&directory, FILES.as_ref())?;
    // 列表只核对发布边界与清单存在性；部署会验证具体 DLL。
    if source == LIBRARY {
        let manifest = open_record(&payload, MANIFEST.as_ref())?.ok_or_else(|| invalid("已下载的 XXMI 库缺少 Manifest.json。"))?;
        if !(1..=MANIFEST_LIMIT).contains(&manifest.metadata()?.len()) {
            return Err(invalid("已下载的 XXMI 库签名清单大小无效。"));
        }
    }
    Ok(receipt.version)
}

pub(super) fn downloaded(data: &Path, source: &str, version: &str) -> io::Result<PathBuf> {
    // 部署端消费路径，但这里仍通过受约束的目录描述符核对收据。
    cached(&existing(data, source)?, source, version)?;
    Ok(data.join(LOCATION[0]).join(LOCATION[1]).join(source).join(version).join(FILES))
}

pub(super) fn contains(data: &Path, source: &str, version: &str) -> io::Result<bool> {
    let result = existing(data, source).and_then(|dir| cached(&dir, source, version));
    Ok(absent_as_none(result)?.is_some())
}

pub(super) fn list(data: &Path, source: &str) -> io::Result<Vec<Version>> {
    let Some(directory) = absent_as_none(existing(data, source))? else {
        return Ok(Vec::new());
    };
    let mut versions = Vec::new();
    for entry in fs::read_dir(descriptor(&directory))? {
        let entry = entry?;
        let name = entry.file_name();
        // 私有暂存目录以点开头，从不作为版本枚举。
        let Some(tag) = name.to_str().filter(|tag| valid_tag(tag)) else {
            continue;
        };
        if entry.file_type()?.is_dir() {
            versions.extend(absent_as_none(cached(&directory, source, tag))?);
        }
    }
    // 同一时间发布的标签按原始文本倒序，不依赖磁盘枚举顺序。
    versions.sort_unstable_by(|a, b| (&b.published_at, &b.version).cmp(&(&a.published_at, &a.version)));
    Ok(versions)
}

/// 附件必须是经过计划复核并回到起点的同一组打开句柄。
pub(crate) fn publish(data: &File, plan: &PackagePlan, (zip, manifest): (File, Option<File>)) -> io::Result<()> {
    plan.validate(&plan.source, &plan.version)?;
    plan.zip.check_length(&zip)?;
    let manifest = match (&plan.manifest, manifest) {
        (Some(member), Some(file)) => {
            member.check_length(&file)?;
            Some((file, member.size))
        }
        (None, None) => None,
        _ => return Err(invalid("3DMigoto 发行附件与独立签名清单不符。")),
    };
    let parent = source_dir(data, &plan.source, child)?;
    // 暂存目录与发布目标在同一文件系统，错误退出时由 TempDir 清理。
    let temp =
        tempfile::Builder::new().prefix(".download-").permissions(fs::Permissions::from_mode(0o700)).tempdir_in(descriptor(&parent))?;
    let staging = File::open(temp.path())?;
    let ready = child(&staging, "ready".as_ref())?;
    let files = temp.path().join("ready").join(FILES);
    fs::create_dir(&files)?;
    // 伴随清单先落盘；解包不会让同名 ZIP 条目覆盖它。
    if let Some((file, size)) = manifest {
        let mut out = File::create_new(files.join(MANIFEST))?;
        if io::copy(&mut file.take(size + 1), &mut out)? != size {
            return Err(invalid("3DMigoto 独立签名清单长度不符。"));
        }
        out.sync_all()?;
    }
    archive::extract(zip, &files)?;
    archive::sync_directories(&files)?;
    let receipt = Receipt {
        source: plan.source.as_str(),
        version: Version { version: plan.version.as_str(), size: plan.zip.size, published_at: plan.published_at.as_str() },
    };
    publish_ready(&parent, (&staging, &ready), receipt)
}

fn publish_ready(parent: &File, (staging, ready): (&File, &File), receipt: Receipt<&str>) -> io::Result<()> {
    // 正文文件和目录同步后才写收据，半成品不能成为已发布版本。
    save(ready, RECEIPT.as_ref(), &receipt)?;
    let tag = receipt.version.version;
    // 并行下载同一个版本时保留首个已提交结果，不覆盖既有目录。
    match renameat_with(staging, "ready", parent, tag, RenameFlags::NOREPLACE) {
        Ok(()) => parent.sync_all(),
        // 目标已存在并不等于成功，还要核对胜出版本的收据和正文。
        Err(Errno::EXIST) => cached(parent, receipt.source, tag).map(|_| ()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn only_committed_cache_versions_are_resolvable_offline() -> anyhow::Result<()> {
        let data = tempfile::tempdir()?;
        let source = "gimi";
        let parent = source_dir(&open_existing(data.path())?, source, child)?;
        let stage = child(&parent, ".download-test".as_ref())?;
        // 模拟外部创建的同名目录：没有收据就不是可部署版本。
        let _unowned = child(&parent, "v1.0".as_ref())?;
        let ready = child(&stage, "ready".as_ref())?;
        let files = child(&ready, FILES.as_ref())?;
        let mut ini = File::create_new(descriptor(&files).join("d3dx.ini"))?;
        ini.write_all(b"ini")?;
        assert!(list(data.path(), source)?.is_empty());
        assert!(!contains(data.path(), source, "v1.0")?);
        assert!(downloaded(data.path(), source, "v1.0").is_err());

        // 仅完成改名和收据提交的新版本可由离线部署定位。
        let receipt = Receipt { source, version: Version { version: "v2.0", size: 42, published_at: "2026-01-01T00:00:00Z" } };
        publish_ready(&parent, (&stage, &ready), receipt)?;
        assert!(contains(data.path(), source, "v2.0")?);
        let versions = list(data.path(), source)?;
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].version, "v2.0");
        assert_eq!(downloaded(data.path(), source, "v2.0")?, data.path().join("3DMigoto/packages/gimi/v2.0/files"));
        Ok(())
    }
}
