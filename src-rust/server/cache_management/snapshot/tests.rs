//! 同一次读取的分配量、历史与现有业务引用共同决定可释放的上界。
use super::*;
use crate::server::cache_management::{Claim, Observation, Owner, Stamp, Usage};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    time::UNIX_EPOCH,
};

fn record(out: &mut Inventory, path: &Path, (source, usage): (Source, Usage)) -> io::Result<()> {
    let file = File::open(path)?;
    // 两个业务记录共享父号，仍各自保有原来的来源身份。
    let owner = Owner { source, task: Some(43), label: "测试安装".into() };
    let claim = Claim { owner, key: "记录代一".into(), usage, reason: "来源已核对".into() };
    out.observe(claim, path.to_owned(), &file)
}

fn snapshot(found: Inventory) -> io::Result<Snapshot> {
    // 固定在所有本轮创建文件的保留期之后，无需改变真实机器的时钟。
    let now = SystemTime::now() + Duration::from_secs(120);
    Snapshot::build(found, now, Duration::from_secs(60))
}

#[test]
fn shared_task_reference_accounts_once_and_protection_wins() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("volume.zip");
    File::create_new(&path)?.write_all(b"release")?;
    let mut found = Inventory::default();
    record(&mut found, &path, (Source::Download, Usage::Released(Some(UNIX_EPOCH))))?;
    record(&mut found, &path, (Source::GameInstall, Usage::RecoveryRequired))?;
    let result = snapshot(found)?;
    let summary = result.summary(None);
    // 同一物理正文虽有两份任务证据，归入游戏父任务，恢复引用撤回释放资格。
    assert_eq!(summary["files"], 1);
    assert_eq!(summary["estimated"], "0");
    assert_eq!(summary["allocated"], summary["recoveryRequired"]);
    // 同一组的受保护状态既体现在摘要，也体现在可选项列表。
    let row = &result.page(None, 0)?["items"][0];
    assert_eq!(row["source"], "game_install");
    assert_eq!(row["state"], "RecoveryRequired");
    assert_eq!(row["orphaned"], false);
    assert_eq!(result.items[0].claims.len(), 2);
    Ok(())
}

#[test]
fn sparse_file_and_two_hardlinks_use_allocated_blocks() -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("sparse");
    let alias = dir.path().join("alias");
    let mut file = File::create_new(&path)?;
    // 文件逻辑长度远大于首块的实际分配，真值从内核元数据取。
    file.set_len(256 << 20)?;
    file.write_all(b"start")?;
    fs::hard_link(&path, &alias)?;
    // 第二个名字引用同一物理数据，不产生第二份占用。
    let bytes = (file.metadata()?.blocks() * 512).to_string();
    let mut found = Inventory::default();
    for name in [path, alias] {
        record(&mut found, &name, (Source::Download, Usage::Released(None)))?;
    }
    // 两个名字解除前，即使都属于已结算任务也不预报可回收字节。
    let summary = snapshot(found)?.summary(None);
    assert_eq!(summary["files"], 1);
    assert_eq!(summary["shared"], bytes);
    assert_eq!(summary["allocated"], bytes);
    assert_eq!(summary["estimated"], "0");
    Ok(())
}

#[test]
fn refuses_overflow_without_publishing_truncated_totals() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut found = Inventory::default();
    // 注入存储设备返回的极端计数，避免为了运行回归真的分配海量空间。
    for name in ["first", "second"] {
        let path = dir.path().join(name);
        File::create_new(&path)?.write_all(b"body")?;
        record(&mut found, &path, (Source::Proton, Usage::InUse))?;
    }
    // 每个文件单独都能表示，只有汇总时才会溢出。
    found.entries[0].stamp.allocated = u64::MAX;
    found.entries[1].stamp.allocated = 1;
    assert!(snapshot(found).err().is_some_and(|error| error.to_string().contains("溢出")));
    Ok(())
}

fn leaf(inode: u64, path: String) -> Observation {
    Observation {
        path: path.into(),
        // 独立 inode 和不同分配量，仅文件名及展示属性参与展示归并。
        stamp: Stamp {
            device: 1,
            inode,
            mount: 1,
            links: 1,
            // 直接以 inode 作为计量值，使丢失或重复一个成员都会改变预期总量。
            allocated: inode,
            directory: false,
            modified: UNIX_EPOCH,
            changed: (0, 0),
        },
        claim: Claim {
            owner: Owner { source: Source::GameInstall, task: Some(1), label: "测试安装".into() },
            key: inode.to_string(),
            usage: Usage::Released(Some(UNIX_EPOCH)),
            reason: "来源已核对".into(),
        },
    }
}

#[test]
fn groups_before_display_paging() -> io::Result<()> {
    let mut entries = vec![leaf(1, format!("游戏资源/{:032x}.zst", 1))];
    // 不同摘要的下载块之间夹着超过一页的普通文件。
    entries.extend((2..=52).map(|i| leaf(i, format!("游戏资源/{i:032x}.bin"))));
    entries.extend((53..=102).map(|i| leaf(i, format!("游戏资源/{i:032x}.zst"))));
    let scan = snapshot(Inventory { entries, ..Inventory::default() })?;
    let summary = scan.summary(None);
    // 按钮和空间摘要面向真实文件；只有页数面向合并后的行。
    assert_eq!(summary["items"], 102);
    assert_eq!(summary["files"], 102);
    assert_eq!(summary["safeItems"], 102);
    assert_eq!(summary["displayRows"], 52);
    assert_eq!(summary["allocated"], (1..=102).sum::<u64>().to_string());
    let first = scan.page(None, 0)?;
    assert_eq!(first["next"], 50);
    assert_eq!(first["items"].as_array().unwrap().len(), 50);
    let row = &first["items"][0];
    assert_eq!(row["id"], "0");
    assert_eq!(row["gameDownloadBlock"], true);
    assert_eq!(row["count"], 51);
    assert_eq!(row["groupFiles"], 102);
    assert_eq!(row["groupAllocated"], summary["allocated"]);
    assert_eq!(row["allocated"], (1 + (53..=102).sum::<u64>()).to_string());
    assert_eq!(row["estimated"], row["allocated"]);
    // 第二页按展示偏移起算，不应重新列出第一页已经归并的分卷。
    let last = scan.page(None, 50)?;
    assert_eq!(last["items"][0]["id"], "50");
    assert_eq!(last["items"][1]["id"], "51");
    assert_eq!(last["items"][0]["gameDownloadBlock"], false);
    assert_eq!(last["items"].as_array().unwrap().len(), 2);
    assert!(last["next"].is_null());
    check_member_pages(&scan)
}

fn check_member_pages(scan: &Snapshot) -> io::Result<()> {
    let first = scan.members("0", 0)?;
    // 续页游标是组内偏移。原始编号按原始快照顺序返回，即使中间有间隙。
    let expected: Vec<_> =
        std::iter::once(0).chain(52..=100).map(|i| json!({"id":i.to_string(),"allocated":(i + 1).to_string()})).collect();
    assert_eq!(first, json!({"items":expected,"next":50}));
    let last = scan.members("0", 50)?;
    assert_eq!(last, json!({"items":[{"id":"101","allocated":"102"}],"next":null}));
    assert_eq!(scan.members("0", 51)?, json!({"items":[],"next":null}));
    assert!(scan.members("0", 52).is_err());
    // 单项、非代表成员和非规范十进制编号都不能访问成员列表。
    for invalid in ["1", "52", "00", "+0", "102"] {
        assert!(scan.members(invalid, 0).is_err(), "{invalid}");
    }
    // 非代表编号不能展开，但仍须能被手动预览单独选中。
    assert_eq!(scan.selected("101", None)?.0, 101);
    assert_eq!(scan.selected("101", None)?.1.stamp.allocated, 102);
    Ok(())
}

#[test]
fn separates_same_name_with_different_display_attributes() -> io::Result<()> {
    let mut entries: Vec<_> = (1..=9).map(|i| leaf(i, format!("{i}/part.zip"))).collect();
    // 每个变体只改一个分组条件，避免状态看似相同就把其他任务收入同一行。
    entries[2].claim.owner.source = Source::Proton;
    entries[3].claim.owner.task = Some(2);
    entries[4].claim.usage = Usage::InUse;
    entries[5].claim.reason = "结算凭据不同".into();
    entries[6].stamp.directory = true;
    // 用不可选状态验证共享标记，避免共享保护规则顺便修改状态或原因。
    entries[7].claim.usage = Usage::InUse;
    entries[7].stamp.links = 2;
    entries[8].claim.usage = Usage::InUse;
    let scan = snapshot(Inventory { entries, ..Inventory::default() })?;
    let page = scan.page(None, 0)?;
    let rows = page["items"].as_array().unwrap();
    assert_eq!(rows.len(), 7);
    assert_eq!(rows[0]["count"], 2);
    assert_eq!(scan.members("0", 0)?, json!({"items":[{"id":"0","allocated":"1"},{"id":"1","allocated":"2"}],"next":null}));
    // 受保护的同名项仍归并统计，但不能查询成员，也不能加入清理。
    assert_eq!(rows[1]["count"], 2);
    assert_eq!(rows[1]["estimated"], "0");
    assert_eq!(rows[1]["allocated"], "14");
    let id = rows[1]["id"].as_str().unwrap();
    assert!(scan.members(id, 0).is_err());
    assert!(scan.selected(id, None).is_err());
    assert!(rows[2..].iter().all(|row| row["count"] == 1));
    Ok(())
}

#[test]
fn game_download_blocks_keep_source_task_and_state_boundaries() -> io::Result<()> {
    let mut entries: Vec<_> = (1..=7).map(|i| leaf(i, format!("游戏资源/{i:032x}.zst"))).collect();
    // 候选树的同格式文件及其他来源的压缩文件仍按原名展示。
    entries[2].path = format!("候选/{:032x}.zst", 3).into();
    entries[3].claim.owner.source = Source::Download;
    entries[4].claim.owner.task = Some(2);
    entries[5].claim.usage = Usage::InUse;
    entries[6].claim.usage = Usage::InUse;
    let scan = snapshot(Inventory { entries, ..Inventory::default() })?;
    let page = scan.page(None, 0)?;
    let rows = page["items"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0]["gameDownloadBlock"], false);
    assert_eq!(rows[1]["gameDownloadBlock"], false);
    // 同一任务只合并状态相同的成员；受保护块保留计量但不能选择。
    assert_eq!(rows[2]["count"], 2);
    assert_eq!(rows[3]["count"], 2);
    assert_eq!(rows[3]["selectable"], false);
    assert_eq!(rows[4]["count"], 1);
    assert_eq!(rows[4]["taskId"], "2");
    Ok(())
}
