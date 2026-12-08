//! 回归夹具覆盖正文被改写与提交点先消失的两条退役路径。

use super::{Change, DownloadSpec, Generation, MemberPlan, Phase, Publication, Stage, TaskId, TransferJournal, cache, invalid};
use crate::server::{
    download::{Integrity, hash_span, storage::Target},
    game_install::transfer::Disposition,
};
use std::{
    fs::{self, File},
    io,
    path::Path,
};

struct Plan<'a> {
    root: &'a Path,
    parent: i64,
}

// 两条附件共享父目录，但各自的成员序号、传输号和叶名不得互换。
impl MemberPlan for Plan<'_> {
    fn root(&self) -> &Path {
        self.root
    }
    fn parent(&self) -> i64 {
        self.parent
    }
    fn digest(&self) -> &str {
        "fixture"
    }
    fn id_at(&self, index: usize) -> io::Result<TaskId> {
        match index {
            0 | 1 => Ok(TaskId(self.parent + index as i64 + 1)),
            _ => Err(invalid("成员序号越界")),
        }
    }
    // 两个附件叶子直接在同一父目录，测试无需创建额外的业务子树。
    fn destination(&self, index: usize, _: bool) -> io::Result<File> {
        self.id_at(index)?;
        cache::open_task(self.root, self.parent).map(|(_, directory)| directory)
    }
    fn spec(&self, index: usize) -> io::Result<DownloadSpec> {
        self.id_at(index)?;
        let target = self.root.join(self.parent.to_string()).join(format!("{index}.zip"));
        // 来源不附带上游摘要，日志只能靠发布时保存的本地摘要完成复核。
        Ok(DownloadSpec {
            sources: vec!["https://github.com/example/archive.zip".into()],
            expected_length: Some(4),
            target,
            sha256: None,
            md5: None,
            source_range: None,
            launcher_installer: false,
            chunks: None,
            connections: None,
            bytes_per_second: None,
        })
    }
    fn disposition(&self) -> io::Result<Disposition> {
        Ok(Disposition::Run)
    }
    fn is_migoto(&self) -> bool {
        true
    }
}

// 经过生产的登记、发布屏障及提交步骤，测试不直接构造终态日志。
fn publish(db: &TransferJournal, plan: &Plan<'_>, index: usize) -> io::Result<TaskId> {
    let spec = plan.spec(index)?.validated()?;
    let target = Target::anchor(&spec.target)?;
    let id = db.reserve_member((plan, index), &target, &spec)?;
    // 原始文件身份由真实暂存目录提供，不能只生成一条大小相同的记录。
    let stage = Stage::allocate(&target)?;
    let key = db.register_stage(Generation::initial(id), &stage)?;
    stage.write_at(0, b"data")?;
    db.set_phase(key, Change { phase: Phase::Verifying, intent: None, error: None })?;
    let digest = hash_span(stage.file(), 0..4, &|| false)?;
    // 正文有本地摘要，但没有上游真实性证明，不能记为已验证来源。
    db.prepare_publication(key, &stage, Publication { length: 4, digest, integrity: Integrity::Unverified })?;
    // 先移动原文件再提交终态，以便重启后能核对发布时的 inode。
    stage.publish(&target)?;
    db.complete_publication(key)?;
    Ok(id)
}

#[test]
fn no_upstream_hash_rechecks_bytes_and_retirement_preserves_unknown_files() -> io::Result<()> {
    let cache_root = tempfile::tempdir()?;
    let root = cache_root.path();
    let plan = Plan { root, parent: cache::allocate(root)? };
    let store = TransferJournal::new(root.to_owned());
    let good = publish(&store, &plan, 0)?;
    let edited = publish(&store, &plan, 1)?;
    // 无归属叶子放在有效槽内，确保成功回收日志也不会递归删除槽目录。
    let log = store.dir(edited)?.join("extra");
    let () = fs::write(&log, b"unowned")?;

    // 新日志实例模拟重启，不继承旧进程内的快速证明。
    let reopened = TransferJournal::new(root.to_owned());
    reopened.recover()?;
    let ordinary = plan.spec(0)?.target;
    let replaced = plan.spec(1)?.target;
    let old = File::open(&replaced)?;
    assert_eq!(reopened.member_is_migoto(edited), Some(true));
    assert!(reopened.member_proof(&plan, 1, &old)?);
    // 原路径、对象和长度不变，只用内容改写推翻先前的发布证明。
    let () = fs::write(&replaced, b"edit")?;
    assert!(reopened.member_proof(&plan, 1, &old).is_err());

    let mut forgotten = Vec::new();
    reopened.retire_private_members(&plan, |id| forgotten.push(id))?;
    // 退役以磁盘目录顺序扫描，不对回调的成员顺序作承诺。
    forgotten.sort_unstable();
    assert_eq!(forgotten, vec![good, edited]);
    // 退役可以解除成员归属，但只有仍能确权的正文才允许删除。
    assert!(reopened.registered_members(&plan)?.is_empty());
    assert!(!ordinary.exists());
    let edited_bytes = fs::read(&replaced)?;
    let unknown_bytes = fs::read(&log)?;
    assert_eq!(edited_bytes, b"edit");
    assert_eq!(unknown_bytes, b"unowned");
    assert_eq!(fs::read_dir(log.parent().unwrap())?.count(), 1);
    Ok(())
}

#[test]
fn retirement_finds_request_without_transfer_commit_after_restart() -> io::Result<()> {
    let cache_root = tempfile::tempdir()?;
    let root = cache_root.path();
    let plan = Plan { root, parent: cache::allocate(root)? };
    let store = TransferJournal::new(root.to_owned());
    let spec = plan.spec(0)?.validated()?;
    let target = Target::anchor(&spec.target)?;
    let id = store.reserve_member((&plan, 0), &target, &spec)?;
    let slot_dir = store.dir(id)?;
    // 模拟提交点已删、请求尚存时退出；不靠尚未落盘的内存索引证明归属。
    cache::remove_file(&slot_dir, "transfer.json")?;
    let reopened = TransferJournal::new(root.to_owned());
    assert!(reopened.recover()?.is_empty());
    // 相同路径上的冻结请求与初始重试代号仍足以完成回收。
    reopened.retire_private_members(&plan, |_| panic!("未注册的传输不能从索引中删除"))?;
    assert!(!slot_dir.exists());
    Ok(())
}
