//! 模拟业务意图已提交、传输回执尚未提交的崩溃点；
//! 整个测试不启动网络或访问用户根。

use super::tests::{assert_file_bytes, write_fixture};
use super::*;
use crate::server::{
    cache_management::{in_test_home, test_settlement_lease},
    task_cache,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

const URL: &str = "https://example.test/package";

// 每个场景拥有独立的编号空间；
// 安装器和下载器只通过同一个真实缓存交换证据。
struct Fixture {
    root: tempfile::TempDir,
    db: TransferJournal,
}

impl Fixture {
    fn new() -> io::Result<Self> {
        let root = tempfile::tempdir()?;
        let db = super::tests::new_cache(root.path())?;
        Ok(Self { root, db })
    }

    fn cache(&self) -> PathBuf {
        self.root.path().join("cache")
    }

    fn job(&self, digest: &str) -> io::Result<(TaskId, Value, Target)> {
        // 先由安装器分配编号并落盘冻结版本，此时传输尚不存在。
        let id = task_cache::allocate(&self.cache())?;
        let dir = self.db.dir(TaskId(id))?;
        let job = json!({
            "id": id, "kind": "proton", "phase": "downloading", "release_id": "fixture",
            "release": {"id": "fixture", "size": 4, "url": URL, "checksum": digest},
            "work_name": id.to_string()
        });
        task_cache::write_json(&dir, "job.json", &job)?;
        Ok((TaskId(id), job, Target::anchor(&dir.join("archive"))?))
    }
}

// 除特别指定 SHA-512 的用例外，请求的长度和摘要必须与冻结记录精确相等。
fn spec(target: &Target) -> DownloadSpec {
    let mut spec = DownloadSpec::new(URL, target.path());
    spec.expected_length = Some(4);
    spec.sha256 = Some([0xab; 32]);
    spec
}

// 只更新业务日志，不模拟下载器确认该控制动作。恢复要处理的正是这段窗口。
fn set_job_phase(dir: &Path, job: &mut Value, phase: &str) -> io::Result<()> {
    job["phase"] = json!(phase);
    task_cache::write_json(dir, "job.json", job)
}

#[test]
fn only_independent_terminal_transfers_notify_cache() -> io::Result<()> {
    in_test_home("server::download::recovery::ownership_tests::only_independent_terminal_transfers_notify_cache", terminal_signal)
}

fn terminal_signal() -> io::Result<()> {
    let (signals, _host) = test_settlement_lease()?;
    let signal = signals.join("download");
    let fx = Fixture::new()?;
    let target = Target::anchor(&fx.root.path().join("ordinary"))?;
    let ordinary = Generation::initial(fx.db.reserve(&target, &spec(&target), None)?);
    // Paused 已持久化但仍有目标占用，不能给自动清理登记。
    fx.db.set_phase(ordinary, Change { phase: Phase::Paused, intent: Some(Intent::Pause), error: None })?;
    assert!(!signal.exists());
    fx.db.release(ordinary, Phase::Cancelled)?;
    assert_eq!(checked_record(&fx.db.dir(ordinary.task)?, ordinary)?.phase, Phase::Cancelled);
    assert!(signal.is_file());
    // 模拟宿主已消费信号；重放同一终态及父组件的子传输不应产生第二次触发。
    fs::remove_file(&signal)?;
    fx.db.release(ordinary, Phase::Cancelled)?;
    let (child, _, archive) = fx.job(&"ab".repeat(32))?;
    fx.db.reserve(&archive, &spec(&archive), Some((child.0, "proton")))?;
    fx.db.release(Generation::initial(child), Phase::Cancelled)?;
    assert!(!signal.exists());
    // 自动清理信号无法写入也不能覆写已经落盘的传输终态。
    fs::create_dir(&signal)?;
    let failed = Generation::initial(fx.db.reserve(&target, &spec(&target), None)?);
    fx.db.release(failed, Phase::Failed)?;
    assert_eq!(checked_record(&fx.db.dir(failed.task)?, failed)?.phase, Phase::Failed);
    assert!(signal.is_dir());
    Ok(())
}

#[test]
fn reservation_and_business_ownership_commit_together() -> io::Result<()> {
    let fx = Fixture::new()?;
    let (id, mut job, target) = fx.job(&"ab".repeat(32))?;
    let dir = fx.db.dir(id)?;
    let spec = spec(&target);
    let reserve = || fx.db.reserve(&target, &spec, Some((id.0, "proton")));
    // 缺失工作目录绑定时，拒绝预留不能留下半个传输或占用目标。
    job["work_name"] = Value::Null;
    task_cache::write_json(&dir, "job.json", &job)?;
    assert!(reserve().is_err());
    assert!(!dir.join("transfer.json").exists());
    assert!(fx.db.recover()?.is_empty());
    job["work_name"] = json!(id.0.to_string());
    task_cache::write_json(&dir, "job.json", &job)?;
    assert_eq!(reserve()?, id);
    assert_eq!(fx.db.active_target(&target)?, Some(id));
    // 不调用下载器 pause：业务控制与传输回执之间的崩溃仍须恢复为静止。
    for phase in ["pausing", "queued", "paused"] {
        fx.db.set_phase(Generation::initial(id), Change { phase: Phase::Downloading, intent: Some(Intent::Run), error: None })?;
        set_job_phase(&dir, &mut job, phase)?;
        let items = fx.db.recover()?;
        assert_eq!((items[0].key.task, items[0].phase), (id, Phase::Paused));
    }
    // 取消与暂停不同：收敛到终态后必须释放目标。
    set_job_phase(&dir, &mut job, "cancelling")?;
    assert_eq!(fx.db.recover()?[0].phase, Phase::Cancelled);
    assert_eq!(fx.db.active_target(&target)?, None);
    Ok(())
}

#[test]
fn a_numbered_cache_directory_cannot_be_claimed_by_another_owner() -> io::Result<()> {
    let fx = Fixture::new()?;
    let (owner, _, target) = fx.job(&"ab".repeat(32))?;
    let (other, _, _) = fx.job(&"ab".repeat(32))?;
    let request = spec(&target);
    // 数字目录只属于该安装任务；普通传输、同摘要的另一任务或另一组件都不得占用。
    for binding in [None, Some((other.0, "proton")), Some((owner.0, "dxvk"))] {
        assert!(fx.db.reserve(&target, &request, binding).is_err());
    }
    // 安装任务也不能借有效业务日志向旧目录或任意外部路径写入。
    let old = fx.root.path().join(format!(".install-{}", "ab".repeat(32)));
    fs::create_dir(&old)?;
    let outside = Target::anchor(&old.join("archive"))?;
    assert!(fx.db.reserve(&outside, &spec(&outside), Some((owner.0, "proton"))).is_err());
    assert!(fx.db.recover()?.is_empty());
    assert_eq!(fx.db.reserve(&target, &request, Some((owner.0, "proton")))?, owner);
    assert_eq!(fx.db.active_target(&target)?, Some(owner));
    Ok(())
}

#[test]
fn frozen_source_length_and_digest_are_required_before_attachment() -> io::Result<()> {
    let fx = Fixture::new()?;
    for hash_len in [32, 64] {
        let (id, _, target) = fx.job(&"ab".repeat(hash_len))?;
        // 业务层接受两种摘要；
        // 传输层不能把 SHA-512 的前半段伪装成 SHA-256。
        let mut good = spec(&target);
        if hash_len == 64 {
            good.sha256 = None;
        }
        let bind = |request: &DownloadSpec| fx.db.reserve(&target, request, Some((id.0, "proton")));
        // 每次仅替换一个字段，确保其它匹配项不能掩盖不符的证据。
        let mut bad = good.clone();
        bad.sources = vec!["https://example.test/unrelated".into()];
        assert!(bind(&bad).is_err());
        bad = good.clone();
        bad.expected_length = Some(3);
        assert!(bind(&bad).is_err());
        bad = good.clone();
        bad.sha256 = Some([0xcd; 32]);
        assert!(bind(&bad).is_err());
        if hash_len == 64 {
            // 无传输级摘要时，追加未冻结的镜像也会改变实际接收字节的来源。
            bad = good.clone();
            bad.sources.push("https://mirror.test/package".into());
            assert!(bind(&bad).is_err());
        }
        // 失败的多个尝试不应留下状态，随后完全匹配的请求仍能接管该编号。
        assert!(!fx.db.dir(id)?.join("transfer.json").exists());
        assert_eq!(bind(&good)?, id);
    }
    Ok(())
}

#[test]
fn altered_frozen_release_cannot_control_an_existing_transfer() -> io::Result<()> {
    let fx = Fixture::new()?;
    for field in ["kind", "release", "checksum"] {
        // SHA-512 不会进入 DownloadSpec.sha256，
        // 仍须绑定原始业务摘要。
        let (id, mut job, target) = fx.job(&"ab".repeat(64))?;
        let mut request = spec(&target);
        request.sha256 = None;
        fx.db.reserve(&target, &request, Some((id.0, "proton")))?;
        // 拉取提交后才更换业务记录，后到的取消操作不再来自原来的所有者。
        match field {
            "kind" => job["kind"] = json!("dxvk"),
            "release" => {
                job["release_id"] = json!("other");
                job["release"]["id"] = json!("other");
            }
            _ => job["release"]["checksum"] = json!("cd".repeat(64)),
        }
        set_job_phase(&fx.db.dir(id)?, &mut job, "cancelling")?;
        let recovered = fx.db.recover()?.into_iter().find(|item| item.key.task == id).unwrap();
        assert_eq!(recovered.phase, Phase::RecoveryConflict, "{field}");
        // 冲突不是取消成功；恢复必须继续占用目标，等待人工核对。
        assert_eq!(fx.db.active_target(&target)?, Some(id));
    }
    Ok(())
}

#[test]
fn terminal_cleanup_removes_only_owned_transfer_files() -> io::Result<()> {
    let fx = Fixture::new()?;
    let (id, mut job, target) = fx.job(&"ab".repeat(32))?;
    fx.db.reserve(&target, &spec(&target), Some((id.0, "proton")))?;
    let stage = Stage::allocate(&target)?;
    let key = fx.db.register_stage(Generation::initial(id), &stage)?;
    let layout = RangeLayout { source_index: 0, final_url: URL.into(), strong_etag: Some("\"fixed\"".into()), length: 4, chunk_size: 4 };
    // 创建完整的代、布局和块回执，让清理面对真实的成组文件。
    fx.db.begin_ranges(key, (&layout, None))?;
    stage.write_at(0, b"body")?;
    fx.db.checkpoint(key, stage.file(), Block { offset: 0, bytes: b"body" })?;
    let cache = fx.cache();
    // 绑定先暴露固定父目录的身份；提交完成回执之前不能暴露最终文件身份。
    let binding = transfer_binding(&cache, id.0)?.expect("安装任务已绑定");
    assert_eq!(binding, (target.path().to_owned(), pack_identity(target.location()?.0), None,));
    let dir = fx.db.dir(id)?;
    // 名字像另一块回执的用户文件，不能仅凭前缀或所在目录删除。
    let foreign = dir.join(format!("block-{}-4.json", key.number));
    write_fixture(&foreign, b"keep this file")?;
    // 活动传输不能清理；业务和传输都终止后，重复清理也不能吞掉旁人的文件。
    assert!(!discard_finished(&cache, id.0)?);
    fx.db.release(key, Phase::Cancelled)?;
    set_job_phase(&dir, &mut job, "cancelled")?;
    assert!(discard_finished(&cache, id.0)?);
    assert!(discard_finished(&cache, id.0)?);
    assert_eq!(transfer_binding(&cache, id.0)?, None);
    for removed in ["request.json", "transfer.json", "retry.json"] {
        assert!(!dir.join(removed).exists());
    }
    assert!(!dir.join(format!("retry-{}.json", key.number)).exists());
    assert!(!dir.join(format!("block-{}-0.json", key.number)).exists());
    assert!(!dir.join(format!("layout-{}.json", key.number)).exists());
    assert!(!dir.join(stage.name()).exists());
    assert!(dir.join("job.json").is_file());
    assert_file_bytes(foreign, b"keep this file")?;
    Ok(())
}

#[test]
fn published_inode_is_exposed_only_after_the_completed_receipt() -> io::Result<()> {
    // 业务记录使用独立计算的固定十六进制 SHA-256，不依赖下载器的摘要编码。
    const BODY_SHA256: &str = "230d8358dc8e8890b4c58deeb62912ee2f20357ae92a5cc861b98e68fe31acb5";
    let fx = Fixture::new()?;
    let bytes = b"body";
    let (id, _, target) = fx.job(BODY_SHA256)?;
    let mut request = spec(&target);
    request.sha256 = Some(super::super::integrity::hash_bytes(bytes));
    fx.db.reserve(&target, &request, Some((id.0, "proton")))?;
    let stage = Stage::allocate(&target)?;
    let key = fx.db.register_stage(Generation::initial(id), &stage)?;
    stage.write_at(0, bytes)?;
    fx.db.record_eof(key, stage.file(), bytes.len() as u64)?;
    fx.db.set_phase(key, Change { phase: Phase::Verifying, intent: None, error: None })?;
    let (digest, integrity) = super::super::integrity::verify(stage.file(), &request, &|| false)?;
    fx.db.prepare_publication(key, &stage, Publication { length: 4, digest, integrity })?;
    let cache = fx.cache();
    let published_id = || -> io::Result<_> { Ok(transfer_binding(&cache, id.0)?.expect("已绑定的安装任务").2) };
    // 三次查询均从缓存读取；不能把发布意图或者当前路径存在误当作完成回执。
    assert_eq!(published_id()?, None);
    stage.publish(&target)?;
    // 即使名称已可见，Publishing 仍不能授权安装器使用最终身份。
    assert_eq!(published_id()?, None);
    fx.db.complete_publication(key)?;
    assert_eq!(published_id()?, Some(pack_identity(identity(&target.final_file()?)?)));
    Ok(())
}

#[test]
fn moving_an_unbound_job_folder_requires_a_terminal_business_record() -> io::Result<()> {
    let fx = Fixture::new()?;
    let (id, mut job, _) = fx.job(&"ab".repeat(32))?;
    let cache = fx.cache();
    let dir = fx.db.dir(id)?;
    assert_eq!(transfer_binding(&cache, id.0)?, None);
    // 仅移动其他子树不影响此任务；
    // 没有传输记录也不表示其工作目录可以移动。
    check_moving_targets(&cache, None, |p| p.starts_with(fx.root.path().join("outside")))?;
    // 未绑定传输时仍以业务终态为准；
    // 暂停与排队的工作目录以后还需继续使用。
    for phase in ["queued", "downloading", "paused", "cancelling", "failed", "cancelled"] {
        set_job_phase(&dir, &mut job, phase)?;
        assert_eq!(check_moving_targets(&cache, None, |p| p.starts_with(&dir)).is_ok(), matches!(phase, "failed" | "cancelled"), "{phase}");
    }
    Ok(())
}
