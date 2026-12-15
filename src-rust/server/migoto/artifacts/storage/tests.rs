//! 以保留的旧布局校验声明，覆盖大小写冲突、越界及活动镜像重定向。
use super::*;

#[test]
fn bundled_layout_preserves_historical_storage() -> io::Result<()> {
    let layout = storage()?;
    // 历史任务和归档在这些路径上已存在，资源更新无需复制或重写它们。
    assert_eq!((&*layout.root, &*layout.mounted, &*layout.deployment_receipt), ("3DMigoto", "dx12", "deployment.json"));
    assert_eq!((&*layout.packages, &*layout.payload, &*layout.package_receipt), ("packages", "files", "receipt.json"));
    // 旧签名发行没有存储表，仍使用随包的历史路径。
    check_active(None)?;
    check_active(Some(layout)).map(drop)
}

#[test]
fn bundle_names_cannot_escape_or_overlap_managed_slots() -> io::Result<()> {
    let mut layout = bundled()?;
    layout.root = "../another".into();
    assert!(layout.validate().is_err());
    layout.root = TASK_DIRECTORY.to_ascii_lowercase();
    assert!(layout.validate().is_err());
    let mut layout = bundled()?;
    // 防止把挂载根占到数字任务，或在大小写不敏感的卷上与下载缓存重叠。
    layout.mounted = "42".into();
    assert!(layout.validate().is_err());
    layout.mounted = layout.packages.to_ascii_uppercase();
    assert!(layout.validate().is_err());
    Ok(())
}

#[test]
fn valid_mirror_layout_still_cannot_redirect_deployment() -> io::Result<()> {
    let mut candidate = bundled()?;
    // 单独检查时成立的名称也不能由活动镜像变更既有存储地址。
    candidate.root = "other-storage".into();
    candidate.validate()?;
    assert!(check_active(Some(&candidate)).is_err());
    Ok(())
}
