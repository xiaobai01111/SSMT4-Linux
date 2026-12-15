//! 使用独立目录和固定安装证据，测试结果不依赖本机发行版。
use super::*;
use serde_json::json;
use std::{
    fs, io,
    os::unix::fs::{PermissionsExt, symlink},
};
use tempfile::tempdir;

fn snapshot(status: &str) -> Value {
    // 会话和桌面状态不属于软件包补证范围，所有夹具都要保留其值。
    let mut snapshot = json!({"systemdUser":"unknown","cgroup":"unknown","electron":"available"});
    for component in COMPONENTS {
        snapshot[component.key] = json!(status);
    }
    snapshot
}

fn verify(installed: &[&str], expected: &[&str]) {
    // 同时覆盖 unknown 和 unavailable 两种候选状态。
    let mut base = snapshot("unknown");
    base["cp"] = json!("unavailable");
    let mut actual = base.clone();
    // FnOnce 约束确保全体依赖至多共享一次软件包查询。
    supplement(&mut actual, &[], || installed.iter().map(|s| s.to_string()).collect());
    for key in expected {
        base[key] = json!("present");
    }
    assert_eq!(actual, base);
}

#[test]
fn distribution_aliases_only_supply_positive_evidence() {
    // 四种发行版的拆包方式各自独立，包名不能当作运行时验证。
    verify(
        &["libarchive13t64", "libarchive-tools", "libc-bin", "umu-launcher", "libvulkan1"],
        &["libarchive", "bsdtar", "getent", "umu", "vulkan"],
    );
    verify(&["libarchive", "vulkan-icd-loader", "bubblewrap-suid", "coreutils"], &["libarchive", "bsdtar", "vulkan", "bwrap", "cp"]);
    verify(&["python3-umu-launcher", "glibc-common", "coreutils-single", "mesa-vulkan-drivers"], &["umu", "getent", "cp", "vulkan"]);
    verify(&["libarchive13", "bsdtar", "libvulkan_radeon", "gamemoded"], &["libarchive", "bsdtar", "vulkan", "gamemode"]);
}

#[test]
fn executable_and_package_do_not_prove_session_availability() {
    let mut state = snapshot("unavailable");
    state["cp"] = json!("available");
    let mut expected = state.clone();
    let names =
        ["coreutils", "systemd", "cgroup-tools", "electron", "bsdtar", "libarchive-devel", "mesa", "vulkan-tools", "umu-launcher-doc"];
    supplement(&mut state, &[], || names.into_iter().map(str::to_owned).collect());
    // systemd 可以为工具补证，不能证明用户总线可用。已验证的 cp 保持原值。
    for key in ["bsdtar", "systemdRun", "systemctl"] {
        expected[key] = json!("present");
    }
    assert_eq!(state, expected);
}

#[test]
fn complete_snapshot_skips_query() {
    let mut actual = json!({"umu":"available","systemdUser":"unknown"});
    let expected = actual.clone();
    // 从未请求过的键不能因为已有安装包而被新增。
    supplement(&mut actual, &[], || panic!("没有待补证项目"));
    assert_eq!(actual, expected);
}

fn executable(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path.parent().expect("目录"))?;
    // 文件仅可执行，不是可运行程序；补证不能启动它。
    fs::write(path, "fixture")?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[test]
fn files_outside_path_remain_evidence_without_package_database() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    let home = root.join("home");
    // 每个目标仅放入一个查找位置，漏查任意 profile 都会使断言失败。
    for relative in [
        "usr/local/bin/bsdtar",
        "run/current-system/sw/bin/getent",
        "run/current-system/profile/bin/umu-run",
        "nix/var/nix/profiles/default/bin/systemd-run",
        "etc/profiles/per-user/fixture/bin/systemctl",
        "home/.local/bin/bwrap",
        "home/.nix-profile/bin/gamemoderun",
        "home/.guix-profile/bin/mangohud",
        "home/.guix-home/profile/bin/gamescope",
        "home/.local/state/nix/profiles/profile/bin/cp",
    ] {
        executable(&root.join(relative))?;
    }
    let mut actual = snapshot("unknown");
    let mut expected = actual.clone();
    // 此时无法读取安装包索引，仍有工具本身的文件证据。
    supplement(&mut actual, &directories(root, &home, ("fixture", Path::new(""))), Packages::new);
    for key in ["bsdtar", "getent", "umu", "systemdRun", "systemctl", "bwrap", "gamemode", "mangohud", "gamescope", "cp"] {
        expected[key] = json!("present");
    }
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn only_active_profiles_and_executable_files_count() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    let state = root.join("state");
    let active = state.join("nix/profile/bin");
    let target = root.join("store/umu-run");
    executable(&target)?;
    executable(&state.join("nix/profiles/profile-1-link/bin/gamemoderun"))?;
    executable(&root.join("outside/gamescope"))?;
    fs::create_dir_all(active.join("bsdtar"))?;
    fs::write(active.join("bwrap"), "fixture")?;
    // 当前 profile 可链接到 store，坏链接和历史 profile 不能提供证据。
    symlink(target, active.join("umu-run"))?;
    symlink("missing", active.join("mangohud"))?;
    let mut actual = snapshot("unavailable");
    let mut expected = actual.clone();
    expected["umu"] = json!("present");
    // 非法的账户名不允许额外引入查找位置。
    assert!(!valid_user("../outside"));
    let dirs = directories(root, &root.join("home"), ("../outside", &state));
    supplement(&mut actual, &dirs, Packages::new);
    assert_eq!(actual, expected);
    Ok(())
}
