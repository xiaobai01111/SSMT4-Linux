//! 没有业务表可比对时，目录层级、发布凭据与包内入口分别约束能够接管的树。

use super::*;
use std::os::unix::fs::PermissionsExt;

fn receipt(text: &str) -> io::Result<Receipt> {
    toml::from_str(text).map_err(io::Error::other)
}

#[test]
fn old_marker_requires_both_a_payload_and_matching_version_component() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let tree = File::open(temp.path())?;
    let saved = receipt("id='sample'\nversion='v1'\nfamily='GE'")?;
    let observed = |site| classification((Kind::resolve("proton").expect("测试组件声明"), &tree), &saved, site);
    assert_eq!(observed(("GE", "v1"))?, None);
    let launcher = temp.path().join("proton");
    // 真实的可执行入口足以离线识别；分类过程本身不会执行程序。
    let write = fs::write(&launcher, b"#!/bin/sh\nexit 1\n");
    write.map_err(|error| io::Error::new(error.kind(), format!("创建测试入口失败：{error}")))?;
    fs::set_permissions(launcher, fs::Permissions::from_mode(0o755))?;
    assert_eq!(observed(("GE", "v1"))?, Some(("binary", true)));
    assert_eq!(observed(("GE", "moved"))?, None);
    Ok(())
}

#[test]
fn frozen_site_survives_renamed_sources_but_does_not_follow_moved_receipts() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let tree = File::open(temp.path())?;
    let saved = receipt("id='sample'\nversion='v1'\nfamily='New'\ninstall_job=12\n[published]\nfamily_dir='Old'\nversion_dir='v1'")?;
    // 发布后的入口可能已损坏，路径正确仍保留卸载权；
    // 仅使用新的显示名不能重获该权利。
    let observed = |site| classification((Kind::resolve("dxvk").expect("测试组件声明"), &tree), &saved, site);
    assert_eq!(observed(("Old", "v1"))?, Some(("binary", true)));
    assert_eq!(observed(("New", "v1"))?, None);
    Ok(())
}
