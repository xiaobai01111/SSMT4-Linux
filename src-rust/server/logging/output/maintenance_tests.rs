//! 使用真实文件锁和 ZIP 提交检验文件名额、成组归档和容量淘汰。

use super::{Session, bundle, maintenance, read_in, tests::history_record};
use crate::logging::storage_policy::StoragePolicy;
use std::{
    fs::{self, File, FileTimes, OpenOptions},
    io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};
use uuid::Uuid;

// 只列新规则管理的归档，旧版压缩包即使在同一目录也不算。
fn archives(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let entries = fs::read_dir(root)?;
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(bundle::is_name) {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

fn add_closed_logs(root: &Path, start: usize, end: usize) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for n in start..end {
        // 固定规范名称，每卷保留独立会话身份，不依赖随机碰撞假设。
        let name = format!("2026-11-27-[00000000-0000-4000-8000-{n:012x}].log");
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(root.join(&name))?;
        // 写入真实正文，归档可读性断言不能误测成空文件。
        io::Write::write_all(&mut file, format!("{}\n", history_record(&format!("日志内容 {n}"))).as_bytes())?;
        // 人工固定 mtime，既检验顺序也不依赖文件系统的时间精度。
        file.set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(n as u64 + 1)))?;
        names.push(name);
    }
    Ok(names)
}

#[test]
fn pending_group_waits_for_active_tenth_log() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path();
    let policy = StoragePolicy::default();
    let names = add_closed_logs(root, 0, 9)?;
    let mut active = Session::begin(File::open(root)?, &Uuid::new_v4().to_string(), policy)?;
    active.append_records(b"active\n", 1).1?;
    // 并发写者不能为第十一卷删掉等待打包的原件，也不能归档活跃卷。
    let next = Session::begin(File::open(root)?, &Uuid::new_v4().to_string(), policy);
    assert_eq!(next.err().expect("没有空闲文件名额").kind(), io::ErrorKind::StorageFull);
    assert!(archives(root)?.is_empty());
    assert!(names.iter().all(|name| root.join(name).is_file()));
    // 显式关闭才释放活跃卷锁，并由同一个写者发起这批归档。
    active.finish()?;
    let dir = File::open(root)?;
    assert_eq!(archives(root)?.len(), 1);
    assert_eq!(read_in(&dir, &names[0])?, [history_record("日志内容 0")]);
    assert!(!root.join(&names[0]).exists());
    Ok(())
}

#[test]
fn sixth_bundle_replaces_oldest_then_byte_budget_reclaims_another() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path();
    let dir = File::open(root)?;
    let mut policy = StoragePolicy::default();
    let first = add_closed_logs(root, 0, 10)?;
    maintenance::maintain(&dir, policy, (0, 0))?;
    let oldest = archives(root)?.pop().expect("首批已归档");
    let next = add_closed_logs(root, 10, 20)?;
    maintenance::maintain(&dir, policy, (0, 0))?;
    // 模拟升级前已积累大量文本卷，启动维护必须分成独立的十卷包。
    add_closed_logs(root, 20, 60)?;
    maintenance::maintain(&dir, policy, (0, 0))?;
    assert_eq!(archives(root)?.len(), 5);
    assert!(!oldest.exists());
    assert!(read_in(&dir, &first[0]).is_err());
    assert_eq!(read_in(&dir, &next[0])?, [history_record("日志内容 10")]);

    // 只留足其余四包的空间，验证在未超包数时也会淘汰最旧包。
    let mut sizes = Vec::new();
    for path in archives(root)? {
        let meta = path.metadata()?;
        sizes.push((meta.modified()?, meta.len()));
    }
    sizes.sort_unstable();
    let newest_bytes: u64 = sizes[1..].iter().map(|(_, bytes)| bytes).sum();
    policy.max_total_mib = 1;
    let budget = policy.max_total_bytes() - newest_bytes;
    maintenance::prune(&dir, policy, (0, budget))?;
    assert_eq!(archives(root)?.len(), 4);
    assert!(read_in(&dir, &next[0]).is_err());
    Ok(())
}
