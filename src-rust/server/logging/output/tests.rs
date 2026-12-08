//! 用真实文件验证会话隔离、完整行和历史读取边界。

use super::super::storage_policy::StoragePolicy;
use super::*;
use flate2::{Compression, write::GzEncoder};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::{fs::FileTimes, path::Path, time::Duration};

fn id() -> String {
    Uuid::new_v4().to_string()
}

pub(super) fn fixture_dir() -> io::Result<(tempfile::TempDir, File)> {
    // 保留临时目录的所有权，直到以目录描述符发起的操作全部完成。
    let tmp = tempfile::tempdir()?;
    let dir = File::open(tmp.path()).expect("应能打开测试日志目录");
    Ok((tmp, dir))
}

fn gzip_names() -> (String, String) {
    // 历史同时接受旧 gzip 文件名和归档前的分片名。
    let name = part(1);
    let gzip = format!("{name}.gz");
    (name, gzip)
}

pub(super) fn history_record(body: &str) -> String {
    format!("2026-11-27 10:20:30.123 INFO [core] {body}")
}

pub(super) fn windowed_log() -> String {
    // 令牌选项在字节窗口外；后续页和游戏回显里的裸值也不能显示。
    let first = "2026-11-27 10:20:30.123 INFO [application.launch] argv[0..7] (total=9): \"--token\"\n";
    let row = format!("{}\n", history_record("较早行"));
    let old = row.repeat(WINDOW_BYTES / row.len() + WINDOW_LINES + 1);
    format!(
        "{first}{old}{}\n{}",
        concat!(
            "2026-11-27 10:20:30.123 INFO [application.launch] argv[8..8] (total=9): \"fixture-legacy-argv\"\n",
            "2026-11-27 10:20:30.123 INFO [application.launch] env[0..0] (total=1): CUSTOMER_ID=\"fixture-legacy-env\"\n",
            "2026-11-27 10:20:30.123 INFO [runtime.proton.launch] Command: ['fixture-legacy-command']\n",
            "2026-11-27 10:20:30.123 INFO [runtime.proton.launch] Effective WINEDEBUG: fixture-legacy-effective\n",
            "2026-11-27 10:20:30.123 INFO [runtime.proton.launch] Proton 启动自报：command match\n",
            "2026-11-27 10:20:30.123 INFO [application.stdout] fixture-legacy-game-bare\n",
            "2026-11-27 10:20:30.123 ERROR [graphics.dxvk] info: DXVK fixture-legacy-fake-classification\n",
            "2026-11-27 10:20:30.123 INFO [graphics.vulkan.loader] [Vulkan Loader] INFO: Opening /fixture/Driver 1/driver.json *2\n",
            "2026-11-27 10:20:30.123 INFO [graphics.vulkan.loader] [Vulkan Loader] INFO: Opening /fixture/Driver 1/driver.json fixture-legacy-path-suffix\n",
            "2026-11-27 10:20:30.123 INFO [core] Nuxt DevTools 请求授权：https://localhost/__nuxt_devtools__/auth?token=fixture-legacy-link\n",
            "2026-11-27 10:20:30.123 INFO [core] Nuxt DevTools 请求授权：│ fixture-legacy-nuxt-bare │\n",
            "fixture-legacy-orphan-bare\n",
            "2026-11-27 10:20:30.123 ERROR [core.network] 授权失败：Authorization: Bearer fixture-legacy-bearer\n",
            "2026-11-27 10:20:30.123 ERROR [core.launcher] 启动失败：驱动不可用 [诊断 01234567-89ab-4def-8123-456789abcdef]\n",
            "2026-11-27 10:20:30.123 ERROR [core.launcher] 读取失败 [诊断 fixture-legacy-invalid-id]",
        ),
        format_args!("{}\n未完成", history_record("结尾"))
    )
}

pub(super) fn assert_windowed_tail(lines: &[String]) {
    assert_eq!(lines.len(), WINDOW_LINES);
    assert_eq!(lines.last(), Some(&history_record("结尾")));
    assert!(lines.iter().all(|line| !line.contains("fixture-legacy-") && !line.contains("--token")));
    for safe in [
        "[graphics.vulkan.loader] [Vulkan Loader] INFO: Opening /fixture/Driver 1/driver.json *2",
        "[runtime.proton.launch] Proton 启动自报：command match",
        "[core] Nuxt DevTools 请求授权",
        "[core.launcher] 启动失败：驱动不可用 [诊断 01234567-89ab-4def-8123-456789abcdef]",
        "[core.launcher] 读取失败",
    ] {
        assert!(lines.iter().any(|line| line.ends_with(safe)), "缺少 {safe}");
    }
}

pub(super) fn private_fixture(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    // 显式请求私有权限，不依赖 umask 去掉默认的共享权限。
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    io::Write::write_all(&mut file, contents.as_ref())
}

pub(super) use super::read_in as tail;

pub(super) fn gzip_fixture(path: &Path, contents: &str) -> io::Result<()> {
    // 复现旧写者的固定头，不在生产代码中继续生成单成员 gzip。
    let mut encoded = GzEncoder::new(Vec::new(), Compression::fast());
    io::Write::write_all(&mut encoded, contents.as_bytes())?;
    private_fixture(path, encoded.finish()?)
}

#[test]
fn preserves_one_private_file_and_repairs_short_writes() -> io::Result<()> {
    let (tmp, directory) = fixture_dir()?;
    let name = format!("2026-11-27-[{}].log", id());
    let mut writer = LogFile::create_part(&directory, &name)?;
    // 目录中不允许存在额外的游戏文件或编号分片。
    assert_eq!(list(&directory)?, [name.as_str()]);
    // 校验写者实际创建的权限，不能由夹具事后修正。
    assert_eq!(fs::metadata(tmp.path().join(&name))?.permissions().mode() & 0o777, 0o600);
    writer.append_batch(&directory, b"complete\n")?;
    assert!(writer.append_batch(&directory, b"not a line").is_err(), "必须拒绝没有换行的批次");
    // 注入故障后缀，不改变并行测试共用的 RLIMIT_FSIZE。
    writer.file.write_all_at(b"incomplete", writer.complete)?;
    writer.needs_repair = true;
    // 即使正等下一次写入修复，历史也不能显示不完整的尾部。
    assert_eq!(tail(&directory, &name)?, ["[REDACTED]"]);
    writer.append_batch(&directory, b"new\n")?;
    writer.flush(&directory)?;
    let saved = fs::read(tmp.path().join(name))?;
    assert_eq!(saved, b"complete\nnew\n");
    assert_eq!(fs::read_dir(tmp.path())?.count(), 1);
    Ok(())
}

#[test]
fn history_is_bounded_sorted_and_refuses_links() -> io::Result<()> {
    let (tmp, dir) = fixture_dir()?;
    // 链接也用合法的会话文件名，确保拒绝是由文件类型触发。
    let [old, recent, sym, hard] = ["2026-11-26", "2026-11-27", "2026-11-28", "2026-11-29"].map(|date| format!("{date}-[{}].log", id()));
    let files = |name: &str| tmp.path().join(name);
    private_fixture(&files(&old), "old\n")?;
    // 超过窗口的旧数据被舍弃，最新一条完整记录必须仍可见。
    let body = history_record("line");
    let end = history_record("tail");
    let filler = format!("{body}\n");
    private_fixture(&files(&recent), format!("{}{end}\nunfinished", filler.repeat(WINDOW_BYTES / filler.len() + WINDOW_LINES)))?;
    symlink(files(&recent), files(&sym))?;
    // 同一 inode 的两个名字也不能进入历史。
    private_fixture(&files("legacy.jsonl"), "legacy\n")?;
    fs::hard_link(files("legacy.jsonl"), files(&hard))?;
    assert_eq!(list(&dir)?, [recent.clone(), old]);
    for name in [&sym, &hard] {
        assert!(tail(&dir, name).is_err(), "不能通过链接 {name} 读取历史");
    }
    // 文件名严格拒绝非闰年日期和父目录前缀。
    assert!(log_stem(&format!("2026-02-29-[{}].log", id())).is_none());
    assert!(log_stem(&format!("../{recent}")).is_none());
    let lines = tail(&dir, &recent)?;
    assert_eq!(lines.len(), WINDOW_LINES);
    assert!(lines[..WINDOW_LINES - 1].iter().all(|line| line == &body));
    assert_eq!(lines[WINDOW_LINES - 1], end);
    Ok(())
}

pub(super) fn part(index: u32) -> String {
    format!("2026-11-27-[01234567-89ab-4def-8123-456789abcdef]-{index:010}.log")
}

pub(super) fn dated(path: &Path, bytes: &[u8], modified: SystemTime) -> io::Result<()> {
    // 用固定修改时刻排序，不靠休眠或文件系统的写入时间粒度。
    private_fixture(path, bytes)?;
    let file = File::open(path).expect("应能打开刚创建的定时日志夹具");
    file.set_times(FileTimes::new().set_modified(modified))
}

#[test]
fn archived_tail_matches_plain_tail_exactly() -> io::Result<()> {
    let (tmp, dir) = fixture_dir()?;
    let (name, gzip) = gzip_names();
    let path = tmp.path().join(&name);
    let timestamp = UNIX_EPOCH + Duration::from_secs(1_783_000_000);
    let text = windowed_log();
    dated(&path, text.as_bytes(), timestamp)?;
    let expected = tail(&dir, &name)?;
    assert_windowed_tail(&expected);
    let plain = fs::read(&path)?;
    assert_eq!(plain, text.as_bytes());
    let compressed = tmp.path().join(&gzip);
    gzip_fixture(&compressed, &text)?;
    let original = fs::read(&compressed)?;
    fs::remove_file(path)?;
    assert_eq!(list(&dir)?, [gzip.as_str()]);
    assert_eq!(tail(&dir, &gzip)?, expected);
    // 压缩前已打开的下拉选项使用旧文件名，应读到完全相同的内容。
    assert_eq!(tail(&dir, &name)?, expected);
    let archived = fs::read(&compressed)?;
    assert_eq!(archived, original);
    Ok(())
}

#[test]
fn history_prefers_plain_when_legacy_gzip_also_exists() -> io::Result<()> {
    let (tmp, dir) = fixture_dir()?;
    let (name, gzip) = gzip_names();
    let record = history_record("原件");
    let text = format!("{record}\n").repeat(512);
    dated(&tmp.path().join(&name), text.as_bytes(), UNIX_EPOCH)?;
    // 残留 gzip 不替代原件，即使查询名带 gzip 后缀。
    gzip_fixture(&tmp.path().join(&gzip), "归档副本\n")?;
    assert_eq!(list(&dir)?, [name.as_str()]);
    assert_eq!(tail(&dir, &gzip)?, vec![record; 512]);
    Ok(())
}

#[test]
fn archive_rejects_bad_crc_size_and_trailing_bytes() -> io::Result<()> {
    let (tmp, dir) = fixture_dir()?;
    let (_, gzip) = gzip_names();
    let path = tmp.path().join(&gzip);
    gzip_fixture(&path, &"line\n".repeat(256))?;
    let intact = fs::read(&path).expect("应能读取未损坏的 gzip 夹具");
    // 最后八字节分别保存原文 CRC 和长度，可独立损坏。
    let isize = intact.len() - 4;
    let mut oversized = intact.clone();
    oversized[isize..].copy_from_slice(&(64_u32 * 1024 * 1024 + 1).to_le_bytes());
    let mut wrong_crc = intact.clone();
    wrong_crc[isize - 4] ^= 1;
    let mut trailing = intact;
    // 保持 ISIZE 不变，确保额外字节不会被单成员解码器悄悄忽略。
    trailing.extend_from_within(isize..);
    for (bad, case) in [(oversized, "超长原文"), (wrong_crc, "CRC 错误"), (trailing, "多余尾部")] {
        let written = fs::write(&path, bad);
        written.expect("应能覆盖 gzip 夹具");
        assert!(tail(&dir, &gzip).is_err(), "必须拒绝{case}");
    }
    Ok(())
}

#[test]
fn history_validates_parts_and_sorts_equal_times_newest_first() {
    let stem = format!("2026-11-27-[{}]", id());
    let base = format!("{stem}.log");
    let first = format!("{stem}-0000000001.log.gz");
    let last = format!("{stem}-4294967295.log");
    // 轮转编号仍需在 u32 范围内，旧 gzip 后缀只能出现一次。
    assert!(log_stem(&base).is_some() && log_stem(&first).is_some() && log_stem(&last).is_some());
    for invalid in ["-0000000000.log", "-4294967296.log", "-0001.log", ".zip", ".log.gz.gz"] {
        assert!(log_stem(&format!("{stem}{invalid}")).is_none());
    }
    // 相同时间戳下，基础分片相当于编号零，gzip 后缀不参与排序。
    let mut files = [(UNIX_EPOCH, base.clone()), (UNIX_EPOCH, first.clone()), (UNIX_EPOCH, last.clone())];
    files.sort_unstable_by(newest_first);
    assert_eq!(files.map(|(_, name)| name), [last, first, base]);
}

#[test]
fn retention_expires_closed_files_without_touching_active_legacy_or_links() -> io::Result<()> {
    let (tmp, dir) = fixture_dir()?;
    let old = SystemTime::now() - Duration::from_secs(2 * 86_400);
    let path = |name: &str| tmp.path().join(name);
    let expired = part(1);
    let active = part(2);
    let fresh = part(3);
    dated(&path(&expired), b"old\n", old)?;
    dated(&path(&active), b"active\n", old)?;
    dated(&path(&fresh), b"fresh\n", SystemTime::now())?;
    // 真实 flock 来自独立打开的文件，且单链接规则不授权用户目录里的别名。
    let writer = File::open(path(&active))?;
    flock(&writer, FlockOperation::LockExclusive)?;
    let legacy = "legacy.zip";
    dated(&path(legacy), b"old archive\n", old)?;
    let hard = part(4);
    let soft = part(5);
    fs::hard_link(path(legacy), path(&hard))?;
    symlink(path(legacy), path(&soft))?;
    let policy = StoragePolicy { max_days: 1, ..StoragePolicy::default() };
    maintenance::prune(&dir, policy, (0, 0))?;
    assert!(!path(&expired).exists());
    // 只有无锁、可管理且过期的日志应被删除。
    for name in [active.as_str(), fresh.as_str(), hard.as_str(), soft.as_str(), legacy] {
        assert!(path(name).exists());
    }
    Ok(())
}

#[test]
fn retention_hard_count_reserves_a_slot_and_uses_mtime_order() -> io::Result<()> {
    let (tmp, dir) = fixture_dir()?;
    let names = [part(1), part(2), part(3)];
    // 修改时间倒置分片号，不能误用创建次序或名称次序清理。
    for (i, name) in names.iter().enumerate() {
        dated(&tmp.path().join(name), b"line\n", UNIX_EPOCH + Duration::from_secs(3 - i as u64))?;
    }
    let policy = StoragePolicy { max_files: 2, ..StoragePolicy::default() };
    // 给下一卷预留一个名额后，已关闭日志只剩最新的一卷。
    maintenance::prune(&dir, policy, (1, 0))?;
    assert_eq!(list(&dir)?, [names[0].as_str()]);
    Ok(())
}

#[test]
fn retention_preserves_legacy_gzip_and_does_not_grow_past_active_bytes() -> io::Result<()> {
    const MIB: u64 = 1024 * 1024;
    let (tmp, dir) = fixture_dir()?;
    let names = [part(1), part(2), part(3)];
    let path = |i: usize| tmp.path().join(&names[i]);
    dated(&path(0), b"old\n", UNIX_EPOCH + Duration::from_secs(1))?;
    let legacy = path(1).with_extension("log.gz");
    private_fixture(&legacy, "旧版归档")?;
    // 稀疏文件快速构造精确字节边界；旧 gzip 不参与容量清理。
    private_fixture(&path(2), b"active\n")?;
    let writer = fs::OpenOptions::new().write(true).open(path(2))?;
    writer.set_len(MIB - 16 * 1024)?;
    flock(&writer, FlockOperation::LockExclusive)?;
    let policy = StoragePolicy { max_total_mib: 1, ..StoragePolicy::default() };
    maintenance::prune(&dir, policy, (0, 512))?;
    assert_eq!(list(&dir)?.len(), 3);
    let reserved = maintenance::prune(&dir, policy, (0, 32 * 1024));
    assert_eq!(reserved.expect_err("活动日志占用的容量不能通过淘汰释放").kind(), io::ErrorKind::StorageFull);
    assert!(!path(0).exists());
    assert!(legacy.is_file());
    writer.set_len(MIB + 1)?;
    // 文件仍被锁且磁盘已超限，关闭阶段不预留空间，不能报告活动会话失败。
    maintenance::prune(&dir, policy, (0, 0))?;
    assert!(path(2).exists());
    Ok(())
}
