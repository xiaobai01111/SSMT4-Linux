//! 使用私有包数据库和受控进程，不查询测试机器的安装记录。
use super::*;
use std::os::unix::fs::PermissionsExt;
use tempfile::tempdir;

fn put(root: &Path, name: &str, contents: &str) -> io::Result<()> {
    let file = root.join(name);
    fs::create_dir_all(file.parent().expect("测试目录"))?;
    fs::write(file, contents)?;
    Ok(())
}

fn script(root: &Path, location: &str, body: &str) -> io::Result<()> {
    // 以逐行追加方式记录参数，可检测同一份快照是否多次查询。
    let source = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$0.args\"\n{body}\n");
    put(root, location, &source)?;
    fs::set_permissions(root.join(location), fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn names(expected: &[&str]) -> Packages {
    expected.iter().map(|s| s.to_string()).collect()
}

#[test]
fn merges_installed_records_from_all_databases() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    // 已安装且锁定、待卸载均可用。残留配置、未配置、需重装和描述续行不提供证据。
    let records = [
        "Package: libarchive13t64\r\nStatus: hold ok installed",
        "Package: libarchive13t64\r\nStatus: install ok installed",
        "Status: deinstall ok installed\r\nPackage: libc-bin",
        "Package: old-deb\r\nStatus: deinstall ok config-files",
        "Package: pending-deb\r\nStatus: install ok unpacked",
        "Package: broken-deb\r\nStatus: install reinstreq installed",
        "Package: no-status\r\nDescription: continuation\r\n Status: install ok installed",
    ];
    put(root, "var/lib/dpkg/status", &records.join("\r\n\r\n"))?;
    // ALPM 的 epoch 与小数修订号有效，只有名字吻合的普通文件不算目录记录。
    put(root, "var/lib/pacman/local/ALPM_DB_VERSION", "9")?;
    put(root, "var/lib/pacman/local/vulkan-icd-loader-1:1.4.0-2.1/desc", "")?;
    put(root, "var/lib/pacman/local/libarchive-3.8.1-1/desc", "")?;
    put(root, "var/lib/pacman/local/archive-copy-1-1", "")?;
    fs::create_dir(root.join("var/lib/pacman/local/backup"))?;
    // 新旧数据库同时存在时只向新式路径发送一次完整查询。
    put(root, "usr/lib/sysimage/rpm/rpmdb.sqlite", "")?;
    put(root, "var/lib/rpm/Packages", "")?;
    script(root, "usr/bin/rpm", "printf 'libarchive\\nSDL2\\ngpg-pubkey\\ninvalid output\\n'")?;
    assert_eq!(installed(root), names(&["libarchive13t64", "libc-bin", "vulkan-icd-loader", "libarchive", "SDL2"]));
    let args = fs::read_to_string(root.join("usr/bin/rpm.args"))?;
    let database = root.join("usr/lib/sysimage/rpm");
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        ["--query", "--all", "--queryformat", r"%{NAME}\n", "--dbpath", database.to_str().unwrap(), "--noplugins"]
    );
    Ok(())
}

#[test]
fn old_rpm_location_supports_ndb() -> io::Result<()> {
    let temp = tempdir()?;
    // 旧位置并不代表使用旧式数据库文件名。
    put(temp.path(), "var/lib/rpm/Packages.db", "")?;
    script(temp.path(), "bin/rpm", "echo vulkan-loader")?;
    assert_eq!(installed(temp.path()), names(&["vulkan-loader"]));
    Ok(())
}

#[test]
fn incomplete_databases_do_not_start_rpm() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    put(root, "var/lib/rpm/rpmdb.sqlite-wal", "")?;
    fs::create_dir(root.join("var/lib/rpm/Packages"))?;
    fs::create_dir_all(root.join("var/lib/pacman/local/leftover-1.0-1"))?;
    script(root, "usr/bin/rpm", "echo must-not-run")?;
    // 既不采信遗留目录，也不通过运行查询工具初始化数据库。
    assert!(installed(root).is_empty());
    assert!(!root.join("usr/bin/rpm.args").try_exists()?);
    Ok(())
}

#[test]
fn unreadable_databases_and_failed_rpm_have_no_partial_results() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    // 夹具用错误的路径类型模拟失败，以免测试依赖当前用户的权限。
    fs::create_dir_all(root.join("var/lib/dpkg/status"))?;
    put(root, "var/lib/pacman/local", "")?;
    put(root, "var/lib/rpm/Packages", "")?;
    script(root, "usr/bin/rpm", "echo partial-result; exit 1")?;
    assert!(installed(root).is_empty());
    Ok(())
}

#[test]
fn oversized_rpm_keeps_debian_evidence() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    put(root, "var/lib/dpkg/status", "Package: coreutils\nStatus: install ok installed\n")?;
    put(root, "var/lib/rpm/Packages", "")?;
    // 超限后不得保留开头那个合法的包名。
    script(root, "usr/bin/rpm", "echo rpm-only; head -c 1048576 /dev/zero")?;
    assert_eq!(installed(root), names(&["coreutils"]));
    Ok(())
}

#[test]
fn incomplete_rpm_reply_is_discarded_on_timeout() -> io::Result<()> {
    let temp = tempdir()?;
    put(temp.path(), "var/lib/rpm/Packages", "")?;
    script(temp.path(), "usr/bin/rpm", "echo partial-result; sleep 15")?;
    // 即使已产生部分输出，超时也必须回收进程并丢弃整份回执。
    let start = std::time::Instant::now();
    assert!(installed(temp.path()).is_empty());
    assert!(start.elapsed() < Duration::from_secs(6));
    Ok(())
}
