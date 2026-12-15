//! 使用隔离账本固定入队、原子发布和结算的顺序，不依赖线程调度或远程发行。
//! 所有成功历史来自真实的发布与结算入口，而不是预插入的数据库行。

use super::*;
use crate::server::{cache_management::in_test_home, download::DownloadManager};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Seek, Write},
};
use zip::{ZipWriter, write::SimpleFileOptions};

// 非生产标签由临时活动清单提供，测试不能碰到系统的资源目录。
const RELEASE: (&str, &str) = ("wwmi-dx12", "v2.3.4");

mod overtone;

fn set_pin(data: &Path, (size, hash): (u64, [u8; 32])) -> io::Result<()> {
    let source = data.join("resource/3DMigoto");
    fs::create_dir_all(&source)?;
    // 同一发行标签在两次读取之间可重新固定，只有 ZIP 凭据改变。
    let manifest = source.join("sources.toml");
    let written = fs::write(
        &manifest,
        format!(
            r#"[github_releases]
releases_url = "https://api.github.com/repos/{{repo}}/releases"
release_url = "https://api.github.com/repos/{{repo}}/releases/tags/{{tag}}"
download_url = "https://github.com/{{repo}}/releases/download/{{tag}}/{{name}}"
[[sources]]
id = "{}"
name = "WWMI-DX12"
repo = "lekarsenten/wwmi-dx12"
provider = "github_releases"
[sources.assets]
x86_64 = ["wwmi-dx12-{{version}}.zip"]
[sources.pinned]
version = "{}"
size = {size}
sha256 = "{}"
published_at = "2026-01-01T00:00:00Z"
"#,
            RELEASE.0,
            RELEASE.1,
            crate::checksum::hex(hash)
        ),
    );
    written.map_err(|error| io::Error::new(error.kind(), format!("写入测试清单 {}：{error}", manifest.display())))
}

fn body() -> io::Result<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    // 这些路径由原版包发布器检查，不需要提供可运行的 DLL 或游戏文件。
    for name in ["wwmi_dx12.addon64", "wwmi_dx12.ini.seed", "wwmi_dx12/settings.ini"] {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(b"test payload")?;
    }
    Ok(zip.finish()?.into_inner())
}

// 环境变量只由测试子进程设置；多个测试不会共享下载器的独占租约。
fn in_center(name: &str, run: impl FnOnce(&Center<'_>, &UserDirs) -> io::Result<()>) -> io::Result<()> {
    in_test_home(name.trim_start_matches("ssmt4_linux::"), || {
        // 下载服务只读业务库；隔离测试先完成正常首启建库。
        drop(crate::server::database::for_user()?);
        let manager = DownloadManager::new().map_err(io::Error::other)?;
        let center = Center::attach(&manager)?;
        let result = run(&center, &UserDirs::current()?);
        result.and(manager.shutdown().map_err(io::Error::other))
    })
}

#[test]
fn migoto_enqueue_reuses_job_settled_after_initial_cache_miss() -> io::Result<()> {
    let name = concat!(module_path!(), "::migoto_enqueue_reuses_job_settled_after_initial_cache_miss");
    in_center(name, |center, dirs| {
        let data = dirs.data_dir();
        let bytes = body()?;
        set_pin(&data, (bytes.len() as u64, Sha256::digest(&bytes).into()))?;
        let queued = center.enqueue_migoto(RELEASE.0, RELEASE.1)?;
        // 第二次点击已经看到尚未发布的状态，但尚未取得账本锁。
        let probe = packages::requested_install(&data, RELEASE.0, RELEASE.1)?;
        assert!(!probe.0);

        // 首次点击跨过发布与结算屏障，随后才处理已经拿到旧缓存结果的第二次点击。
        settle_published(center, dirs, (&bytes, queued.job_id))?;
        let reused = center.enqueue_migoto_checked(&data, RELEASE, probe)?;
        assert_eq!((reused.job_id, reused.phase.as_str()), (queued.job_id, "complete"));
        // 不只比较应答编号：第二次点击不能生成另一条永久历史。
        let mut store = center.ledger()?;
        let (history, _) = store.history_page(None)?;
        assert_eq!(history.iter().map(|job| job.job_id).collect::<Vec<_>>(), [queued.job_id]);
        Ok(())
    })
}

// 复用真实包发布器，显式分隔其锁外改名与锁内结算。
fn settle_published(center: &Center<'_>, dirs: &UserDirs, (bytes, id): (&[u8], i64)) -> io::Result<()> {
    let job = freeze(center, &dirs.data_dir(), id)?;
    let package = job.package().expect("待发布任务已冻结附件");
    let mut zip = tempfile::tempfile()?;
    zip.write_all(bytes)?;
    zip.rewind()?;
    packages::publish(&dirs.open_data_dir()?, package, vec![zip])?;
    let mut store = center.ledger()?;
    center.settle_migoto(&mut store, &job, "complete")?;
    Ok(())
}

#[test]
fn migoto_enqueue_rejects_reissued_active_pin_before_and_after_freeze() -> io::Result<()> {
    let name = concat!(module_path!(), "::migoto_enqueue_rejects_reissued_active_pin_before_and_after_freeze");
    in_center(name, |center, dirs| {
        let data = dirs.data_dir();
        set_pin(&data, (42, [1; 32]))?;
        let id = center.enqueue_migoto(RELEASE.0, RELEASE.1)?.job_id;
        // 这里只改摘要，确保相同的大小和标签不能被当成同一附件。
        set_pin(&data, (42, [2; 32]))?;
        rejects_reissue(center);

        // 冻结仍然使用最初排队的快照；活动清单保持不同摘要。
        freeze(center, &data, id)?;
        rejects_reissue(center);
        // 拒绝新请求后，原任务仍可按自身冻结身份查询。
        set_pin(&data, (42, [1; 32]))?;
        assert_eq!(center.enqueue_migoto(RELEASE.0, RELEASE.1)?.job_id, id);
        Ok(())
    })
}

fn rejects_reissue(center: &Center<'_>) {
    let error = center.enqueue_migoto(RELEASE.0, RELEASE.1).err().expect("同名换包不能复用任务号");
    assert!(error.to_string().contains("与所请求的固定发行附件不符"));
}

// 使用一个真实附件区间，避免测试依赖特定任务号分配顺序。
fn freeze(center: &Center<'_>, data: &Path, id: i64) -> io::Result<Frozen> {
    let mut store = center.ledger()?;
    let root = store.root.clone();
    let mut job = active(&mut store, id)?.expect("待冻结任务仍在队列");
    let package = job.resolve_package(data)?.expect("未发布版本需解析附件");
    let first = task_cache::reserve_range(&root, package.members(), store.connection()?)?;
    job.freeze(package, first)?;
    Ok(job)
}
