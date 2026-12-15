//! 计划先经过序列化往返，再用真实文件句柄复核和发布。
//! 测试不读取活动来源，也不访问 GitHub。

use super::super::{contains_plan, publish};
use super::*;
use crate::server::filesystem::open_existing;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
};
use zip::{ZipWriter, write::SimpleFileOptions};

// 核心库覆盖 ZIP 与独立清单双成员；预发行标签同时保留构建号。
fn library(zip_size: u64) -> PackagePlan {
    PackagePlan {
        source: LIBRARY.into(),
        repo: "Example/Library".into(),
        version: "v1.0-beta+2".into(),
        published_at: "2026-01-01T00:00:00Z".into(),
        zip: Attachment { name: "LIB-v1.0-beta+2.zip".into(), size: zip_size, sha256: None },
        manifest: Some(Attachment { name: MANIFEST.into(), size: 2, sha256: None }),
        download_url: None,
        runtime_sha256: None,
        asset_pattern: None,
    }
}

// 不主动回卷，检查复核是否把实际交付的句柄放回起点。
fn body(bytes: &[u8]) -> io::Result<File> {
    let mut file = tempfile::tempfile()?;
    file.write_all(bytes)?;
    Ok(file)
}

fn archive(name: &str, bytes: &[u8]) -> anyhow::Result<File> {
    let mut writer = ZipWriter::new(tempfile::tempfile()?);
    writer.start_file(name, SimpleFileOptions::default())?;
    writer.write_all(bytes)?;
    Ok(writer.finish()?)
}

#[test]
fn frozen_members_preserve_bounds_and_available_digests() -> anyhow::Result<()> {
    let bytes = b"zip";
    let mut plan = library(bytes.len() as u64);
    plan.zip.sha256 = Some(Sha256::digest(bytes).into());
    let plan: PackagePlan = serde_json::from_slice(&serde_json::to_vec(&plan)?)?;
    plan.validate(LIBRARY, "v1.0-beta+2")?;
    assert_eq!(plan.members(), 2);
    // 传输日志的本地叶名独立于上游 ZIP 名，签名清单必须独占第二个编号。
    assert_eq!(plan.leaf(0)?, "archive.zip");
    assert_eq!(plan.leaf(1)?, MANIFEST);
    assert!(plan.leaf(plan.members()).is_err());
    assert_eq!(plan.total(), 5);
    // 计划恢复后仍重建同一个精确标签的下载地址。
    let spec = plan.spec(0, "/tmp/archive.zip".into())?;
    assert_eq!(spec.sources, ["https://github.com/Example/Library/releases/download/v1.0-beta+2/LIB-v1.0-beta+2.zip"]);
    assert_eq!(spec.expected_length, Some(3));
    assert_eq!(spec.sha256, plan.zip.sha256);
    assert_eq!((spec.connections, spec.bytes_per_second), (None, None));
    // 摘要缺失不放宽长度约束，也不会凭空增加传输成员。
    let manifest = plan.spec(1, "/tmp/Manifest.json".into())?;
    assert_eq!(manifest.expected_length, Some(2));
    assert_eq!(manifest.sha256, None);
    assert!(plan.spec(2, "/tmp/other".into()).is_err());

    let mut zip = body(bytes)?;
    plan.verify(0, &mut zip)?;
    let mut read = [0; 3];
    zip.read_exact(&mut read)?;
    assert_eq!(&read, bytes);
    // 等长正文也可能损坏；无摘要的独立清单至少要满足冻结长度。
    assert!(plan.verify(0, &mut body(b"bad")?).is_err());
    assert!(plan.verify(1, &mut body(b"extra")?).is_err());
    Ok(())
}

#[test]
fn frozen_plan_rejects_an_unsafe_or_unrelated_release() {
    let mut plan = library(3);
    // 恢复时，不能把已有计划交给另一个来源或标签的任务。
    assert!(plan.validate("gimi", &plan.version).is_err());
    assert!(plan.validate(LIBRARY, "v2").is_err());
    // 仓库必须是两个普通路径分量，不能转成任意地址。
    for repo in ["../Library", "Example/repo/other", "https://other.example"] {
        plan.repo = repo.into();
        assert!(plan.spec(0, "/tmp/archive.zip".into()).is_err());
    }
    plan.repo = "Example/Library".into();
    // 附件名不得跳转路径、插入查询参数或绕过标签匹配。
    for name in ["../LIB-v1.0-beta+2.zip", "LIB-v1.0-beta+2.zip?x=.zip", "other.zip"] {
        plan.zip.name = name.into();
        assert!(plan.validate(LIBRARY, &plan.version).is_err());
    }
    plan = library(3);
    plan.manifest.as_mut().unwrap().name = "../Manifest.json".into();
    assert!(plan.validate(LIBRARY, &plan.version).is_err());
    plan = library(ZIP_LIMIT + 1);
    assert!(plan.validate(LIBRARY, &plan.version).is_err());
}

#[test]
fn package_publish_requires_detached_manifest_and_never_clobbers_cache() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let data = open_existing(temp.path())?;
    let mut zip = archive("d3dx.ini", b"first")?;
    let plan = library(zip.metadata()?.len());
    plan.verify(0, &mut zip)?;
    let files = temp.path().join("3DMigoto/packages/xxmi-libs/v1.0-beta+2/files");
    // 即使 ZIP 已复核，缺少独立清单也不能将暂存转为已下载版本。
    assert!(publish(&data, &plan, vec![zip.try_clone()?]).is_err());
    assert!(!files.exists());

    // 同名 ZIP 条目不能取代签名清单，也不能留下可部署的半成品。
    let mut collision = archive(MANIFEST, b"{}")?;
    let collision_plan = library(collision.metadata()?.len());
    collision_plan.verify(0, &mut collision)?;
    let mut manifest = body(b"{}")?;
    plan.verify(1, &mut manifest)?;
    assert!(publish(&data, &collision_plan, vec![collision, manifest.try_clone()?]).is_err());
    assert!(!files.exists());

    plan.verify(1, &mut manifest)?;
    publish(&data, &plan, vec![zip, manifest])?;
    assert!(contains_plan(temp.path(), &plan)?);
    // 第二次有效发布应复用第一个结果，不能混入替代 ZIP 或签名清单。
    let mut replacement = archive("d3dx.ini", b"other")?;
    let mut manifest = body(b"[]")?;
    plan.verify(0, &mut replacement)?;
    plan.verify(1, &mut manifest)?;
    publish(&data, &plan, vec![replacement, manifest])?;
    let ini = fs::read(files.join("d3dx.ini"))?;
    assert_eq!(ini, b"first");
    let signature = fs::read(files.join(MANIFEST))?;
    assert_eq!(signature, b"{}");
    Ok(())
}
