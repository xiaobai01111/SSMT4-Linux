//! 共用资源联测的临时 HOME 和 Git 仓库，系统调用屏障交给 Python 夹具。

use super::{App, PROTON, save};
use std::{io, path::Path, process::Command};

#[test]
fn cache_inventory_respects_resource_recovery_boundaries() -> io::Result<()> {
    let app = App::new()?;
    // 子清单先发布，随后才轮到总索引，以便切断真实的两阶段操作。
    app.publish_index(100)?;
    save(&app.repo.path().join(PROTON), "version=100\nsources=[]\n")?;
    let commit = app.record_snapshot()?;
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("src-rust/tests/fixtures/cache_resource_scan.py");
    // 只传已冻结提交与两个临时目录，Python 使用测试编译出的正式二进制。
    let status = Command::new("python3")
        .arg("-B")
        .arg(script)
        .arg(env!("CARGO_BIN_EXE_ssmt4-linux"))
        .args([app.home.path(), app.repo.path()])
        .arg(commit)
        .status()?;
    assert!(status.success(), "资源缓存盘点场景失败：{status}");
    Ok(())
}
