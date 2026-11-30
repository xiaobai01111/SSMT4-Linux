//! 使用模拟卷容量验证回收目标，用临时目录核实成功、缺失和失败对预算的影响。
use super::super::{Claim, Inventory, Observation, Owner, Stamp, clean::Batch};
use super::*;
use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

// 测试使用二进制容量单位，与宿主策略换算一致。
const GIB: u64 = 1 << 30;

// 夹具时钟以固定起点计算，不等待真实保留期。
fn epoch(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn released(seconds: u64) -> Usage {
    Usage::Released(Some(epoch(seconds)))
}

fn leaf((inode, name, gib): (u64, &str, u64), (mtime, usage): (u64, Usage)) -> Observation {
    // 只在模型上计量 GiB，实际磁盘测试使用几字节的小文件。
    Observation {
        path: PathBuf::from("/cache/7").join(name),
        stamp: Stamp {
            device: 9,
            inode,
            mount: 1,
            links: 1,
            directory: false,
            allocated: gib * GIB,
            modified: epoch(mtime),
            changed: (0, 0),
        },
        claim: Claim {
            owner: Owner { source: Source::Download, task: Some(7), label: "下载".into() },
            key: format!("cache-{inode}"),
            usage,
            reason: String::new().into(),
        },
    }
}

fn model(entries: Vec<Observation>, partial: bool) -> io::Result<Arc<Snapshot>> {
    // 复用生产快照构建，候选排序看到的分配量已经完成物理去重。
    let mut found = Inventory { entries, ..Inventory::default() };
    if partial {
        found.issues.push("一个数据卷的盘点不完整".into());
    }
    // 固定时钟使文件时间、凭据时间和保留窗口之间的关系可重复。
    Snapshot::build(found, epoch(100), Duration::from_secs(5)).map(Arc::new)
}

fn names<'a>(snapshot: &'a Snapshot, indices: &[usize]) -> Vec<&'a str> {
    // 测试检查对象名称，编号由生产快照的去重和分组决定。
    // 名称只用于断言实际处理顺序，不参与身份认证。
    indices.iter().map(|&index| snapshot.items[index].path.file_name().unwrap().to_str().unwrap()).collect()
}

#[test]
fn orders_by_latest_proof_or_mtime_then_snapshot_position() -> io::Result<()> {
    // 复制同一印记模拟业务对一个文件提交两份可核验的终态记录。
    let a = leaf((1, "a-two-proofs", 1), (1, released(1)));
    let mut newer_proof = a.clone();
    newer_proof.claim.key = "additional-proof".into();
    newer_proof.claim.usage = released(20);
    let snapshot = model(
        vec![
            a,
            newer_proof,
            leaf((6, "f-later-settlement", 1), (1, released(20))),
            leaf((2, "c-same-time", 1), (2, released(8))),
            leaf((3, "b-file-time", 1), (8, released(1))),
            leaf((4, "d-missing-release", 1), (3, Usage::Released(None))),
            leaf((5, "e-active", 1), (4, Usage::InUse)),
        ],
        false,
    )?;
    // 多份独立凭据必须等业务侧能锁内一起复核。保留此项仍能按较晚终态与文件时间排序其他候选。
    // 原件仍计入实际占用，预计可释放量应为零。
    let shared = snapshot.items.iter().find(|item| item.claims.len() == 2).expect("两份凭据的共用正文");
    assert_eq!((shared.state, shared.estimate()), (State::Unknown, 0));
    assert_eq!(names(&snapshot, &ordered(&snapshot)), ["b-file-time", "c-same-time", "f-later-settlement"]);
    Ok(())
}

#[test]
fn defers_layout_until_its_last_block_without_reordering_other_groups() -> io::Result<()> {
    // 同代号在另一个任务下的块不会阻挡当前任务的布局。
    let mut sibling = leaf((7, "block-1-0.json", 1), (50, released(1)));
    sibling.path = PathBuf::from("/cache/8/block-1-0.json");
    sibling.claim.owner.task = Some(8);
    let snapshot = model(
        vec![
            leaf((1, "layout-1.json", 1), (1, released(1))),
            leaf((2, "layout-2.json", 1), (2, released(1))),
            leaf((3, "archive", 1), (10, released(1))),
            leaf((4, "block-1-0.json", 1), (20, released(1))),
            leaf((5, "block-1-65536.json", 1), (30, released(1))),
            leaf((6, "new-leaf", 1), (40, released(1))),
            sibling,
        ],
        false,
    )?;
    // 第一代布局原本最旧，必须排在本代最后一个块之后，即使碰到较新的正文。
    assert_eq!(
        names(&snapshot, &ordered(&snapshot)),
        ["layout-2.json", "archive", "block-1-0.json", "block-1-65536.json", "layout-1.json", "new-leaf", "block-1-0.json",]
    );
    Ok(())
}

#[test]
fn external_body_precedes_older_receipts_of_the_same_generation() -> io::Result<()> {
    let mut data = leaf((11, "data", 1), (40, released(1)));
    // 传输和缓存盘位置不同，但业务记录仍给出同一个冻结代次。
    data.path = PathBuf::from("/external/stage/data");
    data.claim.key = "7/22/data".into();
    let found = model(
        vec![
            data,
            leaf((12, "block-22-0.json", 1), (20, released(1))),
            leaf((13, "layout-22.json", 1), (1, released(1))),
            leaf((14, "other", 1), (30, released(1))),
        ],
        false,
    )?;
    // 正文即使时间更新，也不能让该代凭据先被清掉。
    let order = ordered(&found);
    assert_eq!(names(&found, &order), ["other", "data", "block-22-0.json", "layout-22.json"]);
    // 用户按不同分页顺序选择，也必须在数据和其他正文之后才解除同代检查点。
    for mut selected in [vec![3, 2, 1, 0], vec![1, 3, 0, 2]] {
        manual_order(&found, &mut selected);
        assert!(names(&found, &selected).ends_with(&["block-22-0.json", "layout-22.json"]));
    }
    Ok(())
}

#[test]
fn counts_successful_unlinks_and_stops_at_twenty_gib() -> io::Result<()> {
    let snapshot = model(
        vec![
            leaf((1, "missing", 1), (1, released(1))),
            leaf((2, "failed", 2), (2, released(1))),
            leaf((3, "zero", 0), (3, released(1))),
            leaf((4, "old", 2), (4, released(1))),
            leaf((5, "next", 4), (5, released(1))),
            leaf((6, "youngest", 1), (6, released(1))),
            leaf((7, "protected", 16), (7, Usage::InUse)),
        ],
        false,
    )?;
    // 达到容量上限时连可选的空文件也不加入批次。
    let flat = Batch::capacity(Arc::clone(&snapshot), 26 * GIB);
    assert!(flat.indices.is_empty());
    let batch = Batch::capacity(snapshot, 20 * GIB);
    let directory = tempfile::tempdir()?;
    let parent = directory.path();
    // 错误来自实际把目录当文件解绑。缺失例对应盘点后已由原业务移走的对象。
    fs::create_dir(parent.join("failed"))?;
    fs::File::create_new(parent.join("zero"))?;
    for name in ["old", "next", "youngest", "protected"] {
        fs::File::create_new(parent.join(name))?.write_all(b"body")?;
    }
    // 保存实际尝试顺序，以免只检查最终文件数而漏掉提前停止。
    let mut attempts = Vec::new();
    // 缺失和失败都不能扣减容量目标。零分配项可删除，但目标仍需后面的两次成功。
    batch.process(
        |item| {
            let name = item.path.file_name().unwrap();
            match fs::remove_file(parent.join(name)) {
                Ok(()) => Ok(true),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error),
            }
        },
        |index, outcome| {
            attempts.push((index, outcome.ok()));
            Ok(())
        },
    )?;
    let (indices, outcomes): (Vec<_>, Vec<_>) = attempts.into_iter().unzip();
    assert_eq!(names(&batch.snapshot, &indices), ["missing", "failed", "zero", "old", "next"]);
    assert_eq!(outcomes, [Some(false), None, Some(true), Some(true), Some(true)]);
    // 两个正文成功后恰好回收预算内 6 GiB，最后的可选项和活动项都没动。
    assert!(parent.join("youngest").is_file());
    assert!(parent.join("protected").is_file());
    Ok(())
}

#[test]
fn reports_partial_known_usage_and_preserves_protected_excess() -> io::Result<()> {
    // 覆盖全部四种受保护状态，以及局部扫描失败时仍可计量的已知分配量。
    let mut entries = vec![
        leaf((1, "recent", 2), (99, released(99))),
        leaf((2, "active", 20), (2, Usage::InUse)),
        leaf((3, "recovery", 1), (3, Usage::RecoveryRequired)),
        leaf((4, "unproven", 3), (4, Usage::Unknown)),
    ];
    // 模拟实际重扫时安全项消失，受保护占用仍高于容量上限。
    let protected = model(entries.clone(), true)?;
    entries.push(leaf((5, "safe", 1), (5, released(1))));
    // 重扫后数量下降只来自成功释放的文件，部分范围的状态仍须报告。
    let before = model(entries, true)?;
    let (limit, over, unavailable) = (20 * GIB, 7 * GIB, 26 * GIB);
    assert_eq!(
        before.capacity_report(limit),
        json!({
            "limit":limit.to_string(), "over":over.to_string(), "protected":unavailable.to_string(),
            "reasons":["Safe","Retained","InUse","RecoveryRequired","Unknown","Partial"],
        })
    );
    // 仍超额时只报告真实剩下的状态，不承诺通过清理未知范围补足目标。
    let remaining = protected.capacity_report(limit);
    assert_eq!(remaining["over"], (6 * GIB).to_string());
    assert_eq!(remaining["reasons"], json!(["Retained", "InUse", "RecoveryRequired", "Unknown", "Partial"]));
    assert!(Batch::capacity(protected, limit).indices.is_empty());
    Ok(())
}
