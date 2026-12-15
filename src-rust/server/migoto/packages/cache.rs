//! 版本发布是同一目录中的无覆盖改名；暂存过程和部署都不会修改已发布版本。
//! 离线只复用本盘收据，不缓存远端列表，也不代替部署时的签名校验。

use super::super::sources::{Archive, compiler, overtone, pinned_package, reshade_origin, reshade_runtime, valid_pinned_release};
use super::{
    MANIFEST, MANIFEST_LIMIT, PackagePlan, PackageRow, REQUEST_LIMIT, Version, archive, artifacts, direct_library, invalid, valid_tag,
};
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

// 收据在正文目录外，归档不能自行写入已完成标记。
// 不把运行时摘要写回收据，让旧收据和新收据沿用同一独立来源。
#[derive(Deserialize, Serialize)]
struct Receipt<S> {
    source: S,
    version: Version<S>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<[u8; 32]>,
}

impl<S: AsRef<str>> Receipt<S> {
    fn check_zip(&self, expected: Option<(u64, &[u8; 32])>) -> io::Result<()> {
        if expected.is_some_and(|(size, digest)| self.version.size != size || self.sha256.as_ref() != Some(digest)) {
            if self.source.as_ref() == artifacts::installer()? {
                return Err(invalid("缓存收据与所请求的官方安装器不符。"));
            }
            return Err(invalid("3DMigoto 缓存收据与所请求的 ZIP 不符。"));
        }
        Ok(())
    }
}

impl Receipt<String> {
    fn has_pin(&self) -> bool {
        self.sha256.is_some() && valid_pinned_release(&self.source, (&self.version.version, self.version.size, &self.version.published_at))
    }

    fn check_pin(&self) -> io::Result<()> {
        if artifacts::is_native(&self.source) || artifacts::is_compiler(&self.source) {
            // 两个独立收据都必须与签名清单中的历史记录完整匹配。
            let pin = if artifacts::is_compiler(&self.source) {
                compiler::release(&self.version.version)?
            } else {
                overtone::release(&self.version.version)?.pin()?
            };
            let identity = (self.version.published_at.as_str(), self.version.size, self.sha256);
            return (identity == (pin.published_at.as_str(), pin.size, Some(pin.sha256))).then_some(()).ok_or_else(overtone::unknown);
        }
        if !pinned_package(&self.source) || self.has_pin() {
            return Ok(());
        }
        if self.source == artifacts::installer()? {
            return Err(invalid("缓存收据不符合固定的官方安装器。"));
        }
        Err(invalid(format!("{} 缓存收据不符合固定的官方 ZIP。", self.source)))
    }

    // 直接附件离线复核时读取固定名称，不跟随缓存内的链接或从收据取文件名。
    fn runtime(&self, payload: &File) -> io::Result<(File, &'static str, [u8; 32])> {
        let name = direct_library(&self.source)?.ok_or_else(|| invalid("该来源未声明直接附件。"))?;
        let hash = if artifacts::is_compiler(&self.source) {
            let pin = compiler::release(&self.version.version)?;
            pin.direct.as_ref().ok_or_else(compiler::unknown)?.runtime_sha256
        } else {
            let digest = self.sha256.as_ref().ok_or_else(reshade_origin)?;
            reshade_runtime((&self.version.version, self.version.size, digest))?
        };
        let file = open_record(payload, name.as_ref())?.ok_or_else(|| payload_error(&self.source, io::ErrorKind::NotFound.into()))?;
        Ok((file, name, hash))
    }

    fn into_row(self) -> PackageRow {
        let sha256 = if pinned_package(&self.source) { self.sha256.as_ref().map(crate::checksum::hex) } else { None };
        PackageRow { version: self.version, downloadable: None, sha256 }
    }
}

fn source_dir(data: &File, source: &str, descend: fn(&File, &OsStr) -> io::Result<File>) -> io::Result<File> {
    // 未加载受保护来源时，不能将其缓存误当普通归档。
    artifacts::validate()?;
    super::super::registry::validate()?;
    // 与任务树使用同一描述符约束，不经符号链接/挂载别名定位缓存。
    let layout = artifacts::storage()?;
    let root = descend(data, layout.root.as_ref())?;
    let packages = descend(&root, layout.packages.as_ref())?;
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

fn read_cache(parent: &File, (source, version): (&str, &str), expected: Option<(u64, &[u8; 32])>) -> io::Result<(Receipt<String>, File)> {
    let directory = local_child(parent, version.as_ref())?;
    let file = open_record(&directory, artifacts::storage()?.package_receipt.as_ref())?.ok_or_else(missing)?;
    // 收据不是上游正文；不解析体积不受控的本地条目。
    if file.metadata()?.len() > REQUEST_LIMIT {
        return Err(invalid("3DMigoto 下载收据超过 4 KiB。"));
    }
    let receipt: Receipt<String> = serde_json::from_reader(BufReader::new(file.take(REQUEST_LIMIT)))?;
    // 不接受从其他来源或标签下复制过来的收据。
    if receipt.source != source || receipt.version.version != version {
        return Err(invalid("3DMigoto 缓存收据与发行版本不符。"));
    }
    // 在读取 DLL 之前核对请求身份，账本锁内不读取大文件正文。
    receipt.check_pin()?;
    receipt.check_zip(expected)?;
    Ok((receipt, payload_dir(&directory, source)?))
}

fn payload_dir(directory: &File, source: &str) -> io::Result<File> {
    // 已有发布收据的固定运行库缺件属于损坏，不应再次排队覆盖原目录。
    let name = &artifacts::storage()?.payload;
    let payload = local_child(directory, name.as_ref()).map_err(|error| payload_error(source, error))?;
    if Archive::for_id(source) == Archive::Library {
        check_manifest(&payload)?;
    } else if Archive::for_id(source) == Archive::Addon {
        super::runtime::check_addon_payload(&payload)?;
    }
    Ok(payload)
}

fn payload_error(source: &str, error: io::Error) -> io::Error {
    if error.kind() != io::ErrorKind::NotFound {
        return error;
    }
    match direct_library(source) {
        Ok(Some(name)) => invalid(format!("已下载的 {source} 缺少 {name}。")),
        Ok(None) if artifacts::is_native(source) => invalid(format!("已下载的 {source} 缺少运行库目录。")),
        Ok(None) => error,
        Err(reason) => reason,
    }
}

fn check_manifest(payload: &File) -> io::Result<()> {
    // 缓存只核对清单的存在和大小；部署会验证具体 DLL。
    let manifest = open_record(payload, MANIFEST.as_ref())?.ok_or_else(|| invalid("已下载的公共库缺少 Manifest.json。"))?;
    if !(1..=MANIFEST_LIMIT).contains(&manifest.metadata()?.len()) {
        return Err(invalid("已下载的公共库签名清单大小无效。"));
    }
    Ok(())
}

fn verified(parent: &File, key: (&str, &str), expected: Option<(u64, &[u8; 32])>) -> io::Result<Option<Receipt<String>>> {
    // 旧包的正文边界仍按原规则处理；信任表读取错误不能当作缓存未命中。
    let Some((receipt, payload)) = absent_as_none(read_cache(parent, key, expected))? else { return Ok(None) };
    if direct_library(key.0)?.is_some() {
        let (file, name, hash) = receipt.runtime(&payload)?;
        archive::verify_library(&file, name, &hash)?;
    }
    if artifacts::is_native(key.0) {
        super::runtime::verify(&payload, key.1)?;
    }
    Ok(Some(receipt))
}

pub(super) fn downloaded(data: &Path, (source, version): (&str, &str), expected: Option<(u64, &[u8; 32])>) -> io::Result<PathBuf> {
    let (receipt, payload) = read_cache(&existing(data, source)?, (source, version), expected)?;
    if direct_library(source)?.is_some() {
        // 启动端在将 DLL 复制到私有会话时校验摘要，此处只核对路径和官方身份。
        receipt.runtime(&payload)?;
    }
    let layout = artifacts::storage()?;
    Ok(data.join(&layout.root).join(&layout.packages).join(source).join(version).join(&layout.payload))
}

pub(super) fn present(data: &Path, key: (&str, &str)) -> io::Result<bool> {
    // 账本锁内只观察收据是否出现，命中后的正文校验在锁外完成。
    Ok(absent_as_none(existing(data, key.0).and_then(|dir| read_cache(&dir, key, None)))?.is_some())
}

pub(super) fn contains(data: &Path, key: (&str, &str), expected: Option<(u64, &[u8; 32])>) -> io::Result<bool> {
    let Some(parent) = absent_as_none(existing(data, key.0))? else { return Ok(false) };
    Ok(verified(&parent, key, expected)?.is_some())
}

pub(super) fn list(data: &Path, source: &str) -> io::Result<Vec<PackageRow>> {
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
        if !entry.file_type()?.is_dir() {
            continue;
        }
        versions.extend(verified(&directory, (source, tag), None)?.map(Receipt::into_row));
    }
    // 同一时间发布的标签按原始文本倒序，不依赖磁盘枚举顺序。
    versions.sort_unstable_by(|a, b| {
        let (a, b) = (&a.version, &b.version);
        (&b.published_at, &b.version).cmp(&(&a.published_at, &a.version))
    });
    Ok(versions)
}

/// 附件沿用传输证明；固定发行包的发布入口也校验完整附件摘要。
pub(crate) fn publish(data: &File, plan: &PackagePlan, mut members: Vec<File>) -> io::Result<()> {
    plan.validate(&plan.source, &plan.version)?;
    if members.len() != plan.members() {
        return Err(invalid("3DMigoto 发行附件与计划不符。"));
    }
    // 在创建来源目录之前验证所有传入句柄，损坏的下载不留下目录或收据。
    for (index, file) in members.iter_mut().enumerate() {
        plan.verify(index, file)?;
    }
    let parent = source_dir(data, &plan.source, child)?;
    // 暂存目录与发布目标在同一文件系统，错误退出时由 TempDir 清理。
    let temp =
        tempfile::Builder::new().prefix(".download-").permissions(fs::Permissions::from_mode(0o700)).tempdir_in(descriptor(&parent))?;
    let staging = File::open(temp.path())?;
    let ready = child(&staging, "ready".as_ref())?;
    let files = temp.path().join("ready").join(&artifacts::storage()?.payload);
    if artifacts::is_native(&plan.source) {
        super::runtime::stage(&files, plan, members)?;
    } else {
        stage_archive(&files, plan, members)?;
    }
    // 原版需要附加组件和配置模板同时齐全，不能先发布部分正文。
    if Archive::for_id(&plan.source) == Archive::Addon {
        payload_dir(&ready, &plan.source)?;
    }
    let receipt = Receipt {
        source: plan.source.as_str(),
        version: Version { version: plan.version.as_str(), size: plan.zip.size, published_at: plan.published_at.as_str() },
        sha256: if pinned_package(&plan.source) { plan.zip.sha256 } else { None },
    };
    publish_ready(&parent, (&staging, &ready), receipt)
}

fn stage_archive(files: &Path, plan: &PackagePlan, members: Vec<File>) -> io::Result<()> {
    let mut members = members.into_iter();
    let zip = members.next().ok_or_else(|| invalid("3DMigoto 发行附件缺失。"))?;
    // 文件数和长度已经逐个复核，只有带独立清单的计划会传入第二个文件。
    let manifest = members.next().zip(plan.manifest.as_ref()).map(|(file, member)| (file, member.size));
    stage_payload(files, (zip, manifest), plan.runtime_library()?)
}

fn stage_payload(files: &Path, (zip, manifest): (File, Option<(File, u64)>), runtime: Option<(&str, &[u8; 32])>) -> io::Result<()> {
    fs::create_dir(files)?;
    // 伴随清单先落盘；解包不会让同名 ZIP 条目覆盖它。
    if let Some((file, size)) = manifest {
        let mut out = File::create_new(files.join(MANIFEST))?;
        if io::copy(&mut file.take(size + 1), &mut out)? != size {
            return Err(invalid("3DMigoto 独立签名清单长度不符。"));
        }
        out.sync_all()?;
    }
    // 直接安装器只走数据提取，不执行其中的 PE 程序。
    if let Some(expected) = runtime {
        archive::extract_library(zip, files, expected)?;
    } else {
        archive::extract(zip, files)?;
    }
    archive::sync_directories(files)
}

fn publish_ready(parent: &File, (staging, ready): (&File, &File), receipt: Receipt<&str>) -> io::Result<()> {
    // 正文文件和目录同步后才写收据，半成品不能成为已发布版本。
    save(ready, artifacts::storage()?.package_receipt.as_ref(), &receipt)?;
    let tag = receipt.version.version;
    // 并行下载同一个版本时保留首个已提交结果，不覆盖既有目录。
    match renameat_with(staging, "ready", parent, tag, RenameFlags::NOREPLACE) {
        Ok(()) => parent.sync_all(),
        // 目标已存在并不等于成功，还要核对胜出版本的收据和正文。
        Err(Errno::EXIST) => verified(parent, (receipt.source, tag), receipt.sha256.as_ref().map(|digest| (receipt.version.size, digest)))?
            .ok_or_else(missing)
            .map(drop),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::migoto::sources::RESHADE_ADDON;
    // 历史安装器夹具必须保留原来的正文名称。
    const RESHADE_LIBRARY: &str = "ReShade64.dll";
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[test]
    fn reshade_appended_zip_publishes_only_the_verified_64_bit_library() -> anyhow::Result<()> {
        let data = tempfile::tempdir()?;
        let parent = source_dir(&open_existing(data.path())?, RESHADE_ADDON, child)?;
        let tag = "6.8.0";
        let published_at = "2026-08-02T14:27:02Z";
        let mut writer = ZipWriter::new(io::Cursor::new(Vec::new()));
        writer.start_file("ReShade32.dll", SimpleFileOptions::default())?;
        writer.write_all(b"ignored")?;
        writer.start_file(RESHADE_LIBRARY, SimpleFileOptions::default())?;
        writer.write_all(b"64-bit")?;
        let zip = writer.finish()?.into_inner();
        // 保留 ZIP 本身的相对偏移，模拟 PE 之后附加的归档。
        let installer = [b"MZ fixture".as_slice(), &zip].concat();
        let body = || -> io::Result<File> {
            use io::Seek as _;
            let mut file = tempfile::tempfile()?;
            file.write_all(&installer)?;
            file.rewind()?;
            Ok(file)
        };
        let digest: [u8; 32] = Sha256::digest(&installer).into();
        let size = installer.len() as u64;
        let runtime_digest = Sha256::digest(b"64-bit").into();

        let stage = child(&parent, ".download-test".as_ref())?;
        let ready = child(&stage, "ready".as_ref())?;
        let path = descriptor(&ready);
        let error = stage_payload(&path.join("rejected"), (body()?, None), Some((RESHADE_LIBRARY, &[0; 32]))).unwrap_err();
        assert!(error.to_string().contains("ReShade64.dll SHA-256 不匹配"));
        assert!(list(data.path(), RESHADE_ADDON)?.is_empty());
        fs::remove_dir_all(path.join("rejected"))?;

        stage_payload(&path.join("files"), (body()?, None), Some((RESHADE_LIBRARY, &runtime_digest)))?;
        let receipt = Receipt { source: RESHADE_ADDON, version: Version { version: tag, size, published_at }, sha256: Some(digest) };
        publish_ready(&parent, (&stage, &ready), receipt)?;
        let library = data.path().join("3DMigoto/packages/reshade-addon").join(tag).join("files").join(RESHADE_LIBRARY);
        let runtime = fs::read(&library)?;
        assert_eq!(runtime, b"64-bit");
        assert_eq!(fs::read_dir(library.parent().unwrap())?.count(), 1);
        // 即使正文和伪造的收据互相匹配，离线列表也不接受未获独立核准的安装器。
        let error = list(data.path(), RESHADE_ADDON).err().expect("非官方安装器不能成为离线版本");
        assert!(error.to_string().contains("固定的官方完整附加组件安装器"));
        assert!(!contains(data.path(), (RESHADE_ADDON, "6.8.1"), None)?);
        let error = downloaded(data.path(), (RESHADE_ADDON, tag), Some((size, &runtime_digest))).unwrap_err();
        assert!(error.to_string().contains("官方安装器不符"));
        Ok(())
    }

    #[test]
    fn reshade_receipt_never_hides_corrupt_missing_or_unowned_runtime() -> anyhow::Result<()> {
        let data = tempfile::tempdir()?;
        let parent = source_dir(&open_existing(data.path())?, RESHADE_ADDON, child)?;
        // 使用随包发行身份构造旧收据，而不把伪造的 DLL 摘要存到本地。
        let policy: toml::Value = crate::server::migoto::catalog_fixture()?;
        let source = policy["sources"].as_array().unwrap().iter().find(|row| row["id"].as_str() == Some(RESHADE_ADDON)).unwrap();
        let pin = &source["pinned"];
        let tag = pin["version"].as_str().unwrap();
        let size = pin["size"].as_integer().unwrap() as u64;
        let digest = crate::server::game_install::transfer::decode(pin["sha256"].as_str().unwrap())?;
        let published_at = pin["published_at"].as_str().unwrap();
        let receipt = || Receipt { source: RESHADE_ADDON, version: Version { version: tag, size, published_at }, sha256: Some(digest) };
        let stage = child(&parent, ".download-test".as_ref())?;
        let ready = child(&stage, "ready".as_ref())?;
        let files = child(&ready, "files".as_ref())?;
        // 描述符跨原子改名保持有效，后续改动作用于同一个已发布正文。
        let library = descriptor(&files).join(RESHADE_LIBRARY);
        let mut runtime = File::create_new(&library)?;
        runtime.write_all(b"mutated runtime")?;
        publish_ready(&parent, (&stage, &ready), receipt())?;

        // 发布冲突必须复核胜出的文件，而不是本次暂存目录或匹配的收据。
        let conflict = child(&stage, "ready".as_ref())?;
        let error = publish_ready(&parent, (&stage, &conflict), receipt()).unwrap_err();
        assert!(error.to_string().contains("ReShade64.dll SHA-256 不匹配"));
        // 列表和计划恢复也不能用收据摘要代替 DLL 摘要。
        let error = list(data.path(), RESHADE_ADDON).err().expect("损坏的 DLL 不能列为已安装");
        assert!(error.to_string().contains("ReShade64.dll SHA-256 不匹配"));
        let hit = || contains(data.path(), (RESHADE_ADDON, tag), Some((size, &digest)));
        assert!(hit().unwrap_err().to_string().contains("ReShade64.dll SHA-256 不匹配"));

        // 权限与进程是否为 root 无关：其他用户可写的正文不能归本任务所有。
        fs::set_permissions(&library, fs::Permissions::from_mode(0o660))?;
        assert_eq!(hit().unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        fs::remove_file(&library)?;
        assert!(hit().unwrap_err().to_string().contains("缺少 ReShade64.dll"));
        Ok(())
    }

    #[test]
    fn only_committed_cache_versions_are_resolvable_offline() -> anyhow::Result<()> {
        let data = tempfile::tempdir()?;
        let source = "gimi";
        let parent = source_dir(&open_existing(data.path())?, source, child)?;
        let stage = child(&parent, ".download-test".as_ref())?;
        // 模拟外部创建的同名目录：没有收据就不是可部署版本。
        let _unowned = child(&parent, "v1.0".as_ref())?;
        let ready = child(&stage, "ready".as_ref())?;
        let files = child(&ready, "files".as_ref())?;
        let mut ini = File::create_new(descriptor(&files).join("d3dx.ini"))?;
        ini.write_all(b"ini")?;
        assert!(list(data.path(), source)?.is_empty());
        assert!(!contains(data.path(), (source, "v1.0"), None)?);
        assert!(downloaded(data.path(), (source, "v1.0"), None).is_err());

        // 仅完成改名和收据提交的新版本可由离线部署定位。
        let receipt =
            Receipt { source, version: Version { version: "v2.0", size: 42, published_at: "2026-01-01T00:00:00Z" }, sha256: None };
        publish_ready(&parent, (&stage, &ready), receipt)?;
        assert!(contains(data.path(), (source, "v2.0"), None)?);
        let versions = list(data.path(), source)?;
        assert_eq!(versions.len(), 1);
        assert_eq!(
            serde_json::to_value(&versions[0])?,
            serde_json::json!({"version":"v2.0","size":42,"publishedAt":"2026-01-01T00:00:00Z"})
        );
        assert_eq!(downloaded(data.path(), (source, "v2.0"), None)?, data.path().join("3DMigoto/packages/gimi/v2.0/files"));
        Ok(())
    }
}
