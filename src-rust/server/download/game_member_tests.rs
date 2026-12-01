//! 使用真实回环服务和私有缓存，
//! 测试组内编号、父意图以及跨进程后的正文复核。

use super::{http_fixture::Fixture, persistence::Store, service_lock::ServiceLock, transport::Client, *};
use crate::server::{
    cache_management::in_test_home,
    database::{self, Database},
    game_install::{
        manifest::{Asset, ChunkBlock, ChunkFile, Hash, Install, Plan},
        task_record, transfer,
    },
    task_cache as cache,
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

const ENTRY: &str = "bin/game.exe";

fn manager(cache: &Path) -> Result<DownloadManager> {
    let lock = ServiceLock::acquire(&File::open(cache)?)?;
    let store = Store::durable(cache, lock, None)?;
    Ok(DownloadManager::with_store(Client::new()?, (Limits::default(), store))?)
}

fn isolated(name: &str, run: fn() -> Result<()>) -> io::Result<()> {
    // 同进程的网络和恢复工人都读取隔离配置库，不触碰原生单测进程的 HOME。
    // 隔离覆盖 worker 线程和重开的管理器，而不仅覆盖创建任务的线程。
    let name = format!("server::download::game_member_tests::{name}");
    in_test_home(&name, || run().map_err(|error| io::Error::other(error.to_string())))
}

struct Job {
    id: i64,
    first: i64,
    dir: File,
    header: Value,
    database: Database,
}

impl Job {
    fn seed(root: &Path, server: &Fixture) -> io::Result<Self> {
        Self::freeze(root, Self::plan(server))
    }

    fn plan(server: &Fixture) -> Plan {
        let entry = ENTRY.to_owned();
        // 无需已知游戏标识就能基于发行者的整文件 MD5 验证正文，包括零字节成员。
        let assets = vec![
            Asset {
                path: entry.clone(),
                urls: vec![server.url(0, "/body")],
                size: 4,
                hash: Hash::Md5("841a2d689ad86bd1611447453c22c6fc".into()),
            },
            Asset {
                path: "游戏/空 @.dat".into(),
                urls: vec![server.url(0, "/empty")],
                size: 0,
                hash: Hash::Md5("d41d8cd98f00b204e9800998ecf8427e".into()),
            },
        ];
        Plan {
            required_launcher: None,
            prefix_launcher: None,
            game_id: "new-md5-game".into(),
            folder: "未登记游戏".into(),
            revision: "a4".repeat(32),
            channel: "cn".into(),
            quality: "HD".into(),
            version: "1".into(),
            entry,
            assets,
            install: Install::Files {},
            total_size: 4,
            target_sha256: "5c".repeat(32),
        }
    }

    fn freeze(root: &Path, plan: Plan) -> io::Result<Self> {
        // 测试父号与成员范围走正式分配器，不硬编码第一个内部传输编号。
        let database = database::for_user()?;
        let db = database.read_connection().map_err(io::Error::other)?;
        let id = cache::allocate_after(root, 0, db)?;
        let (_, dir) = cache::open_task(root, id)?;
        let first = cache::reserve_range(root, plan.assets.len(), db)?;
        // 先落盘计划再提交摘要。
        // 重开后的管理器没有原 Plan 的内存引用。
        // SQLite 和重开的下载工人使用同一个目录印记。
        let header = json!({"id":id,"phase":"downloading","first_transfer":first,"transfer_count":plan.assets.len(),
            "directory":object_identity(&dir)?, "snowflake_transfers":true,"plan_sha256":plan.save(&dir)?});
        task_record::save(db, (id, &dir), &header)?;
        Ok(Self { id, first, dir, header, database })
    }

    fn phase(&mut self, phase: &str) -> io::Result<()> {
        self.header["phase"] = json!(phase);
        let db = self.database.read_connection().map_err(io::Error::other)?;
        task_record::save(db, (self.id, &self.dir), &self.header)
    }

    // 单独提交子日志但不启动任何网络工人，
    // 精确制造持久意图先于回执的窗口。
    fn reserve(&self, root: &Path) -> io::Result<(transfer::Frozen, recovery::TransferJournal)> {
        let frozen = transfer::Frozen::load(root, self.id)?;
        let db = recovery::TransferJournal::new(root.to_owned());
        for member in 0..2 {
            frozen.destination(member, true)?;
            let spec = frozen.spec(member)?.validated()?;
            let target = storage::Target::anchor(&spec.target)?;
            assert_eq!(db.reserve_member((&frozen, member), &target, &spec)?, frozen.id_at(member)?);
        }
        Ok((frozen, db))
    }
}

fn server() -> io::Result<Fixture> {
    let fx = Fixture::new(
        r#"{"/body":[{"archive":"body.bin","range":false,"repeat":true}],"/empty":[{"size":0,"range":false,"repeat":true}]}"#,
    )?;
    write_body(fx.path("body.bin"), b"body")?;
    Ok(fx)
}

#[test]
fn finished_block_keeps_its_traffic_and_needs_one_get() -> io::Result<()> {
    isolated("finished_block_keeps_its_traffic_and_needs_one_get", block_traffic)
}

fn block_traffic() -> Result<()> {
    use md5::{Digest, Md5};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    // 服务端支持 Range，因而可以从请求日志区分主动整块 GET 和探测后退回单流。
    let fx = Fixture::new(r#"{"/body":[{"archive":"body.bin","repeat":true}]}"#)?;
    let compressed = zstd::bulk::compress(b"body", 1)?;
    write_body(fx.path("body.bin"), &compressed)?;
    let mut plan = Job::plan(&fx);
    plan.assets.truncate(1);
    // 下载验收绑定压缩对象，文件映射里的摘要和长度对应解码后的正文。
    plan.total_size = compressed.len() as u64;
    plan.assets[0].size = plan.total_size;
    let digest = u128::from_be_bytes(Md5::digest(&compressed).into());
    plan.assets[0].hash = Hash::Md5(format!("{digest:032x}"));
    let file = ChunkFile {
        path: ENTRY.into(),
        size: 4,
        md5: "841a2d689ad86bd1611447453c22c6fc".into(),
        blocks: vec![ChunkBlock { asset: 0, bytes: 4 }],
    };
    plan.install = Install::Blocks { files: vec![file], unpacked_bytes: 4 };
    let job = Job::freeze(root, plan)?;
    let host = manager(root)?;
    let mut final_rate = 0;
    let mut peak_write = 0;
    transfer::download(
        &host,
        (root, job.id),
        (
            |_, _, rate| {
                final_rate = rate.0;
                peak_write = peak_write.max(rate.1);
                Ok(())
            },
            &|_| {},
        ),
    )?;
    // 最后一次回调时已没有活跃成员，
    // 本轮接收的字节仍须留在父任务的测速窗口。
    assert!(final_rate > 0 && peak_write > 0);
    // 同一宿主重开已完成的窗口，应只复核文件，
    // 不能把此前收到的正文再报一次速度。
    let events = std::cell::RefCell::new(Vec::new());
    let report = |p| events.borrow_mut().push(json!(p));
    transfer::download(
        &host,
        (root, job.id),
        (
            |_, _, rate| {
                assert_eq!(rate, (0, 0));
                Ok(())
            },
            &report,
        ),
    )?;
    assert!(events.into_inner().iter().any(|p| p["stage"] == "verifyingMedia" && p["entries"] == 1 && p["bytes"] == compressed.len()));
    let log = fs::read_to_string(fx.path("requests.jsonl"))?;
    let rows = log.lines().map(serde_json::from_str).collect::<serde_json::Result<Vec<Value>>>()?;
    let requests: Vec<_> = rows.iter().filter(|row| row["event"] == "request").collect();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["method"], "GET");
    assert!(requests[0]["range"].is_null());
    Ok(())
}

#[test]
fn group_preserves_files_private_ids_and_detects_same_inode_edit_after_restart() -> io::Result<()> {
    isolated("group_preserves_files_private_ids_and_detects_same_inode_edit_after_restart", reopen_group)
}

fn reopen_group() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let fx = server()?;
    let job = Job::seed(root, &fx)?;
    let host = manager(root)?;
    let ready = transfer::download(
        &host,
        (root, job.id),
        (
            |valid, total, _| {
                assert!(valid <= total);
                Ok(())
            },
            &|_| {},
        ),
    )?;
    let transfer::Outcome::Ready(files) = ready else { panic!("未完成游戏正文") };
    let mut bytes = Vec::new();
    files.open_member(0)?.read_to_end(&mut bytes)?;
    assert_eq!(bytes, b"body");
    assert_eq!(files.open_member(1)?.metadata()?.len(), 0);
    // 公共列表既不能显示内部号，也不应为每个小文件制造一条历史。
    assert!(host.list().is_empty());
    let task = root.join(job.id.to_string());
    // 缓存顶层只枚举父任务。子号已占用，
    // 但不会因为留空数字目录而破坏普通任务枚举。
    assert!(task.join("transfers/0/transfer.json").is_file());
    assert!(task.join("transfers/1/transfer.json").is_file());
    assert!(!root.join(job.first.to_string()).exists());
    assert!(cache::allocate(root)? > cache::range_end(job.first, 2, true)?);
    host.shutdown()?;
    drop(fx);
    // 已下架来源不妨碍本地重开；
    // 再修改同一 inode 等长字节，不能靠旧 SHA/MD5 判完成。
    let reopened = manager(root)?;
    transfer::recheck(&reopened, root, job.id)?;
    write_body(task.join("游戏资源").join(ENTRY), b"evil")?;
    assert!(files.open_member(0).is_err());
    assert!(transfer::recheck(&reopened, root, job.id).is_err());
    reopened.shutdown()?;
    Ok(())
}

#[test]
fn parent_pause_precedes_scheduler_and_orphan_never_replays() -> io::Result<()> {
    isolated("parent_pause_precedes_scheduler_and_orphan_never_replays", orphan_group)
}

fn orphan_group() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let fx = server()?;
    let mut job = Job::seed(root, &fx)?;
    let (frozen, _) = job.reserve(root)?;
    // 只提交父意图，不调用子 pause；
    // 同时删除第二项的 owner，损坏应只隔离该项。
    job.phase("pausing")?;
    let dir = root.join(job.id.to_string()).join("transfers/1");
    let mut record: Value = cache::read_json(&dir, "transfer.json")?.expect("已提交子记录");
    let owner = record.as_object_mut().expect("记录对象").remove("game");
    assert!(owner.is_some());
    cache::write_json(&dir, "transfer.json", &record)?;
    let host = manager(root)?;
    assert_eq!(host.snapshot(frozen.id_at(0)?)?.phase, Phase::Paused);
    assert_eq!(host.snapshot(frozen.id_at(1)?)?.phase, Phase::RecoveryConflict);
    host.shutdown()?;
    Ok(())
}

#[test]
fn running_parent_cannot_dispatch_siblings_before_observing_a_network_pause() -> io::Result<()> {
    isolated("running_parent_cannot_dispatch_siblings_before_observing_a_network_pause", network_pause_group)
}

fn network_pause_group() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let fx = server()?;
    let mut job = Job::seed(root, &fx)?;
    let (frozen, db) = job.reserve(root)?;
    let first = frozen.id_at(0)?;
    let sibling = frozen.id_at(1)?;
    // 子网络暂停已经落盘，但父进程在看到它之前退出，兄弟的旧意图仍是 Run。
    db.set_phase(
        recovery::Generation::initial(first),
        recovery::Change { phase: Phase::Paused, intent: Some(recovery::Intent::NetworkPause), error: None },
    )?;
    let recovered = manager(root)?;
    let stopped = recovered.snapshot(first)?;
    assert_eq!(stopped.phase, Phase::Paused);
    assert!(matches!(stopped.error.as_deref(), Some(DownloadError::NetworkPaused(reason)) if reason == "网络异常，已暂停"));
    // 兄弟由父窗口暂停而非网络耗尽，
    // 不能清除它原有的正常重试预算。
    let held = recovered.snapshot(sibling)?;
    assert_eq!(held.phase, Phase::Paused);
    assert!(held.error.is_none());
    // 等所有工人退出后再看服务端请求日志，排除延迟派发的假阴性。
    recovered.shutdown()?;
    assert!(!fx.path("requests.jsonl").exists());
    // 迟到的整组取消仍能终止两个子任务，
    // 不需要为清理先确认网络异常。
    job.phase("cancelling")?;
    let cancelled = manager(root)?;
    for id in [first, sibling] {
        assert_eq!(cancelled.snapshot(id)?.phase, Phase::Cancelled);
    }
    Ok(())
}

// 直接改写原 inode 而非原子替换；
// 因此此用例能区分 inode 证明和内容证明。
fn write_body(path: std::path::PathBuf, bytes: &[u8]) -> io::Result<()> {
    let result = fs::write(&path, bytes);
    result.map_err(|e| io::Error::new(e.kind(), format!("写测试正文 {}：{e}", path.display())))
}
