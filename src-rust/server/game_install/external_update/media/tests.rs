//! 用独立小文件核对原始下标、共享压缩块、文件顺序和暂存误认。

use super::*;
use crate::{
    checksum::hex,
    server::{
        cache_management::in_test_home,
        database::Database,
        download::{Phase, http_fixture::Fixture},
        filesystem::UserDirs,
        game_install::{
            external_update::scan,
            manifest::{Asset, ChunkBlock, ChunkFile, Hash},
        },
    },
};
use md5::{Digest, Md5};
use std::{
    fs,
    io::Read,
    os::unix::fs::MetadataExt,
    time::{Duration, Instant},
};

fn fixture_chunks() -> io::Result<Vec<Vec<u8>>> {
    // 从实际压缩结果生成摘要，不依赖不同 zstd 版本输出相同编码。
    (*b"ZOA").map(|b| zstd::bulk::compress(&[b], 1)).into_iter().collect()
}

fn fixture_delta(plan: &Plan) -> io::Result<Delta> {
    // 由真实文件决定选择，只复用已有入口，其余正文按冻结的块序号下载。
    let external = tempfile::tempdir()?;
    let () = fs::write(external.path().join("old.exe"), b"O")?;
    let root = File::open(external.path())?;
    scan(&root, plan, &mut |_, _, _, _, _| {})
}

fn asset(index: usize, bytes: &[u8]) -> Asset {
    // 压缩介质签名覆盖的是网络字节，不是最终文件中的单字节片段。
    Asset {
        path: format!("blocks/{index}.zst"),
        size: bytes.len() as u64,
        hash: Hash::Md5(hex(Md5::digest(bytes))),
        urls: vec![format!("https://example.test/{index}")],
    }
}

fn chunk_file(path: &str, body: &[u8], chunks: &[usize]) -> ChunkFile {
    // 每个块都只展开一字节；单独重复块可以发现按资产序号拼接的错误。
    ChunkFile {
        path: path.to_owned(),
        size: body.len() as u64,
        md5: hex(Md5::digest(body)),
        blocks: chunks.iter().map(|&asset| ChunkBlock { asset, bytes: 1 }).collect(),
    }
}

fn plan(chunks: &[Vec<u8>]) -> Plan {
    Plan {
        game_id: "media-fixture".into(),
        folder: "独立测试".into(),
        revision: "12".repeat(32),
        required_launcher: None,
        prefix_launcher: None,
        channel: "cn".into(),
        quality: "HD".into(),
        version: "2".into(),
        entry: "old.exe".into(),
        assets: chunks.iter().enumerate().map(|(i, bytes)| asset(i, bytes)).collect(),
        install: Install::Blocks {
            // 资产排列与正文排列不同，入口只引用中间那个无需传输的块。
            files: vec![
                chunk_file("new.dat", b"AZA", &[2, 0, 2]),
                chunk_file("old.exe", b"O", &[1]),
                chunk_file("shared.dat", b"Z", &[0]),
                // 空正文不得为了凑齐网络成员而发送请求。
                chunk_file("zero.dat", b"", &[]),
            ],
            unpacked_bytes: 5,
        },
        total_size: chunks.iter().map(|b| b.len() as u64).sum(),
        target_sha256: "cd".repeat(32),
    }
}

fn freeze_media(root: &Path, plan: &Plan, assets: &[usize]) -> io::Result<Media> {
    // 通过介质记录冻结成员编号，而不是重开后根据外盘状态另选任务。
    let id = cache::allocate(root)?;
    let (_, dir) = cache::open_task(root, id)?;
    let digest = plan.save(&dir)?;
    let first = task_id::next(id)?;
    Media::freeze(root, (id, &dir), (&digest, assets, Some(first)))?;
    Media::recover(root, id)
}

fn write_selected(media: &Media, chunks: &[Vec<u8>]) -> io::Result<Vec<Option<Stamp>>> {
    // 假设底层已交付选中的对象；未改动入口独占的块根本不写入介质目录。
    let payload = descriptor(media.payload()?);
    media
        .record
        .assets
        .iter()
        .map(|&i| {
            let () = fs::write(payload.join(i.to_string()), &chunks[i])?;
            Stamp::capture(&media.open_asset(i)?).map(Some)
        })
        .collect()
}

#[test]
fn constructs_changed_files_in_frozen_block_order_and_rejects_changed_media() -> io::Result<()> {
    let chunks = fixture_chunks()?;
    let plan = plan(&chunks);
    let delta = fixture_delta(&plan)?;
    let targets: Vec<_> = delta.changes.iter().map(|change| change.path.as_str()).collect();
    assert_eq!(targets, ["new.dat", "shared.dat", "zero.dat"]);
    let cache = tempfile::tempdir()?;
    let media = freeze_media(cache.path(), &plan, &delta.assets)?;
    // 冻结仍含不需要下载的入口，不会用缺入口的部分清单冒充完整计划。
    // 以下复用同一批已验证介质，才能捕捉共享块被首次消费后丢弃的问题。
    let staged = StagedMedia { media: &media, stamps: write_selected(&media, &chunks)?, stop: &|| false };
    let expected: [&[u8]; 3] = [b"AZA", b"Z", b""];
    for (change, bytes) in delta.changes.iter().zip(expected) {
        let mut actual = Vec::new();
        let mut file = staged.open(change)?;
        file.read_to_end(&mut actual)?;
        assert_eq!(actual, bytes, "{}", change.path);
    }
    // 原路径相同的替代对象不得接管已校验的任务，即使是同样的压缩字节。
    let name = descriptor(media.payload()?).join("2");
    let () = fs::rename(&name, name.with_extension("old"))?;
    let () = fs::write(&name, &chunks[2])?;
    let error = staged.open(&delta.changes[0]).expect_err("替代介质不能获得发布权限");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    Ok(())
}

#[test]
fn reports_recovered_and_partial_media_without_counting_either_twice() -> io::Result<()> {
    in_test_home(
        "server::game_install::external_update::media::tests::reports_recovered_and_partial_media_without_counting_either_twice",
        transfer_progress,
    )
}

fn transfer_progress() -> io::Result<()> {
    // 使用签名对应的压缩介质，屏障前后属于同一个独立镜像响应。
    let server = Fixture::new(
        r#"{"/ready":[{"archive":"ready.bin"}],
            "/slow":[{"archive":"slow.bin","gate_body":[4,"partial"]}]}"#,
    )?;
    let chunks = fixture_chunks()?;
    let mut plan = plan(&chunks);
    let () = fs::write(server.path("ready.bin"), &chunks[0])?;
    let () = fs::write(server.path("slow.bin"), &chunks[2])?;
    plan.assets[0].urls = vec![server.url(0, "/ready")];
    plan.assets[2].urls = vec![server.url(0, "/slow")];
    let delta = fixture_delta(&plan)?;
    // 旧下载服务只提交已完成块；慢速块须由本轮的活动窗口派发。
    let media = freeze_media(&cache::root()?, &plan, &delta.assets)?;
    let manager = reopen_with_ready_member(&media)?;
    let ready = chunks[0].len() as u64;
    assert_transfer_samples((&media, &delta, &manager), &server, (ready, ready + chunks[2].len() as u64))
}

fn reopen_with_ready_member(media: &Media) -> io::Result<DownloadManager> {
    // 切换到新调度器，避免把完成成员的内存累计接收量误当作可恢复进度。
    let original = DownloadManager::new().map_err(io::Error::other)?;
    let task = original.submit_game_member(media, 0, &media.destination(0, false)?).map_err(io::Error::other)?;
    // 先等到持久发布提交，才释放旧下载服务的租约。
    assert_eq!(original.wait(task).map_err(io::Error::other)?.phase, Phase::Completed);
    original.shutdown().map_err(io::Error::other)?;
    drop(original);
    DownloadManager::new().map_err(io::Error::other)
}

fn assert_transfer_samples(
    (media, delta, manager): (&Media, &Delta, &DownloadManager),
    server: &Fixture,
    (ready, total): (u64, u64),
) -> io::Result<()> {
    // 只有看到冻结总量中的四个真实顺序字节才放行尾部，不依赖休眠对齐。
    let mut gate = Some(server.path("partial.release"));
    let mut reports = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(4);
    let stop = || Instant::now() >= deadline;
    let mut release_result = Ok(());
    let staged = media.stage((manager, &stop), delta, &mut |bytes, expected| {
        assert_eq!(expected, total);
        assert!((ready..=total).contains(&bytes));
        if let Some(path) = gate.take_if(|_| bytes == ready + 4) {
            release_result = File::create_new(path).map(drop);
        }
        reports.push(bytes);
    });
    release_result?;
    staged?;
    // 首尾分别来自恢复记录与本轮发布，中间的顺序字节不会在交接时重复累计。
    assert_eq!(reports.first(), Some(&ready));
    assert!(reports.contains(&(ready + 4)));
    assert_eq!(reports.last(), Some(&total));
    Ok(())
}

#[test]
fn renumbered_media_keeps_the_frozen_plan_and_reserved_numbers() -> io::Result<()> {
    in_test_home(
        "server::game_install::external_update::media::tests::renumbered_media_keeps_the_frozen_plan_and_reserved_numbers",
        verify_renumbered_media,
    )
}

fn old_media(root: &Path, old: u64) -> io::Result<(PathBuf, Record)> {
    let id = cache::allocate(root)?;
    let (path, task) = cache::open_task(root, id)?;
    let digest = plan(&fixture_chunks()?).save(&task)?;
    // 编号保留到远于当前时钟的位置，跳过这份回执会分配到它的区间之前。
    let first = task_id::next(i64::MAX / 2)?;
    let () = Media::freeze(root, (id, &task), (&digest, &[0, 2], Some(first)))?;
    let (mut saved, _) = Record::load(id, &task)?;
    for stamp in [&mut saved.task, &mut saved.payload] {
        stamp[..8].copy_from_slice(&old.to_le_bytes());
    }
    let () = cache::save(&task, record::NAME.as_ref(), &saved)?;
    Ok((path, saved))
}

fn verify_renumbered_media() -> io::Result<()> {
    let _layout = crate::storage_session(false)?;
    let root = cache::root()?;
    let data = UserDirs::current()?.data_dir();
    let directory = open_existing(&data)?;
    let old = directory.metadata()?.dev() ^ 1;
    let (path, saved) = old_media(&root, old)?;
    let db = Database::open_at(&data.join("fixture.sqlite3")).map_err(io::Error::other)?;
    let conn = db.read_connection().map_err(io::Error::other)?;
    // 没有已登记的卷见证时，不能因 inode 相同便接纳旧编号。
    let refusal = cache::reserve_range(&root, 1, conn).expect_err("不能跳过未核验的父任务");
    assert_eq!(refusal.to_string(), "外部更新任务缓存已换绑");
    let lease = storage_volume::register(data, directory, Some(old))?.ok_or_else(|| invalid("测试卷未签发原卷见证"))?;
    // 放掉当前进程的卷租约，只用已经落盘的见证恢复。
    drop(lease);
    let digest = saved.member_digest();
    let bytes = fs::read(path.join(record::NAME))?;
    let recovered = Media::recover(&root, saved.id)?;
    let last = recovered.id_at(1)?.0;
    assert!(cache::reserve_range(&root, 1, conn)? > last);
    // 子任务仍持有旧摘要；验证时解释设备别名，不能改写选择日志。
    assert!(matches!(recovered.disposition()?, Disposition::Run));
    assert_eq!(recovered.destination(0, false)?.metadata()?.ino(), storage_volume::unpack(saved.payload).1);
    assert_eq!(recovered.digest(), digest);
    assert_eq!(fs::read(path.join(record::NAME))?, bytes);
    reject_replacements(&path, &recovered, &bytes)
}

fn reject_replacements(path: &Path, media: &Media, receipt: &[u8]) -> io::Result<()> {
    let payload = path.join(PAYLOAD);
    let () = fs::rename(&payload, path.join("original-assets"))?;
    let () = fs::create_dir(&payload)?;
    assert_eq!(media.destination(0, false).expect_err("不能接管同名介质").to_string(), "外部更新介质目录已换绑");

    // 持有原目录期间放回同字节回执，新的 inode 仍不拥有已预留的区间。
    // 保留原目录避免 inode 被回收，让同名新目录与原目录同时存在。
    let () = fs::rename(path, path.with_file_name("original-task"))?;
    let () = fs::create_dir(path)?;
    let () = fs::write(path.join(record::NAME), receipt)?;
    assert_eq!(media.check_task().expect_err("不能接管同名任务").to_string(), "外部更新任务缓存已换绑");
    Ok(())
}
