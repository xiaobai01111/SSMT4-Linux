//! 单元测试只验证本地执行边界；真正的 Proton 图形向导由隔离的桌面验收覆盖。

use super::{
    attempt::{self, Attempt, Observation},
    media, pe, supervisor,
};
use rustix::io::{FdFlags, fcntl_getfd};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::FileExt,
    path::Path,
    thread,
    time::{Duration, Instant},
};

fn field(bytes: &mut [u8], at: usize, src: &[u8]) {
    bytes[at..at + src.len()].copy_from_slice(src);
}

// 微型 PE32 样本仅供读取头部，测试从不将它交给任何运行时。
pub(in crate::server::game_install) fn image() -> io::Result<File> {
    let mut raw = [0u8; 512];
    // COFF 声明 i386、一个节、224 字节 PE32 可选头以及可执行标志。
    field(&mut raw, 0, b"MZ");
    field(&mut raw, 60, &64u32.to_le_bytes());
    field(&mut raw, 64, b"PE\0\0");
    field(&mut raw, 68, &0x14cu16.to_le_bytes());
    field(&mut raw, 70, &1u16.to_le_bytes());
    field(&mut raw, 84, &224u16.to_le_bytes());
    field(&mut raw, 86, &2u16.to_le_bytes());
    field(&mut raw, 88, &0x10bu16.to_le_bytes());
    field(&mut raw, 104, &0x1000u32.to_le_bytes());
    field(&mut raw, 156, &2u16.to_le_bytes());
    let section = 88 + 224;
    // 入口 0x1000 对应磁盘偏移 480，实际文件内确有该可执行节的全部字节。
    field(&mut raw, section + 12, &0x1000u32.to_le_bytes());
    field(&mut raw, section + 16, &16u32.to_le_bytes());
    field(&mut raw, section + 20, &480u32.to_le_bytes());
    field(&mut raw, section + 36, &0x2000_0020u32.to_le_bytes());
    let mut file = tempfile::tempfile()?;
    file.write_all(&raw)?;
    Ok(file)
}

#[test]
fn rejects_dll_and_unbacked_entry() -> io::Result<()> {
    let f = image()?;
    // 每项反例从可读的基准头变造一个字段；避免所有输入因夹具本身损坏就被拒绝。
    pe::check(&f)?;
    f.write_all_at(&0x2002u16.to_le_bytes(), 86)?;
    assert!(pe::check(&f).is_err());
    // 相同文件改回可执行标志，但入口已在节外，不能只根据 COFF 标志放行。
    f.write_all_at(&2u16.to_le_bytes(), 86)?;
    f.write_all_at(&0x2000u32.to_le_bytes(), 104)?;
    assert!(pe::check(&f).is_err());
    // 截断可选头后仍须从定长读失败，不能越过文件结尾读取节表。
    f.set_len(100)?;
    assert!(pe::check(&f).is_err());
    Ok(())
}

#[test]
fn relative_drive_is_exclusive() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let prefix = File::open(temp.path())?;
    media::map_drive(&prefix)?;
    let g = temp.path().join("dosdevices/g:");
    assert_eq!(fs::read_link(&g)?, Path::new("../.."));
    assert!(media::map_drive(&prefix).is_err());
    // 即使有人把这个盘符改向别处，也不删除现存链接来替他“纠正”路径。
    fs::remove_file(&g)?;
    std::os::unix::fs::symlink("/outside", &g)?;
    assert!(media::map_drive(&prefix).is_err());
    assert_eq!(fs::read_link(&g)?, Path::new("/outside"));
    Ok(())
}

fn settled(task: &File, sha: &str, token: &str) -> io::Result<Observation> {
    let deadline = Instant::now() + Duration::from_secs(2);
    // 并行测试的子进程可能刚 fork、尚未 exec，暂时仍持有 CLOEXEC 锁。
    // 只重查进行中状态，超时时在断言中报告最后的 Running，避免被误认成预期错误。
    loop {
        match attempt::result(task, (1, sha), token) {
            Ok(Observation::Running) => {
                assert!(Instant::now() < deadline, "释放锁后两秒内的最后状态仍为 Running");
                thread::sleep(Duration::from_millis(2));
            }
            result => return result,
        }
    }
}

#[test]
fn interrupted_or_wrong_attempt_cannot_settle() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let task = File::open(temp.path())?;
    attempt::create_lock(&task)?;
    let guard = attempt::lock(&task)?;
    assert!(fcntl_getfd(&guard)?.contains(FdFlags::CLOEXEC));
    let item = Attempt::fresh(&task, "plan", "key")?;
    item.save(&task)?;
    // 真正持有执行锁时，观察器应直接返回 Running，不经过终态等待。
    assert!(matches!(attempt::result(&task, (1, "plan"), &item.token)?, Observation::Running));
    drop(guard);
    // 模拟监督进程未写退出回执；无活动锁绝不等价于退出零。
    assert!(settled(&task, "plan", &item.token).is_err());
    assert!(Attempt::fresh(&task, "plan", "key").is_err());
    attempt::consume(&task, &item.token)?;
    assert!(attempt::consume(&task, &item.token).is_err());
    item.finish(&task, (Ok(7), None))?;
    // 回执的非零退出码是可观察终态；错误令牌或计划摘要仍无权使用它。
    assert!(matches!(settled(&task, "plan", &item.token)?, Observation::Exited(7)));
    assert!(settled(&task, "wrong", &item.token).is_err());
    assert!(settled(&task, "plan", "wrong").is_err());
    Ok(())
}

#[test]
fn helper_takes_only_a_task_and_nonce() {
    let token = "00".repeat(16);
    let args = |extra: &[&str]| extra.iter().map(OsString::from).collect::<Vec<_>>().into_iter();
    assert!(supervisor::arguments(args(&["1", &token])).is_ok());
    // 额外的命令、负编号和外部路径都不属于私有启动协议。
    assert!(supervisor::arguments(args(&["1", &token, "setup.exe"])).is_err());
    assert!(supervisor::arguments(args(&["-1", &token])).is_err());
    assert!(supervisor::arguments(args(&["1", "/tmp/setup.exe"])).is_err());
}
