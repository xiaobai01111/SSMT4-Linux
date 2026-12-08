//! 升级或迁移不能把不明目录变成本体。用相同的正式收据测试两种不同的认领路径。

use super::*;
use crate::server::{download::object_identity, filesystem::open_existing};
use serde_json::json;

impl Fixture {
    // V5 没有目录签名与安装索引；不能用这两个 NULL 当作接受任意本体的通行证。
    fn legacy(&mut self) -> Result<()> {
        let reset = "UPDATE game_installations SET body_id=NULL,integrity_sha256=NULL";
        let changed = self.db.connection()?.execute(reset, [])?;
        assert_eq!(changed, 1);
        let removed = self.db.connection()?.execute("DELETE FROM game_installed_metadata", [])?;
        assert_eq!(removed, 1);
        Ok(())
    }

    fn old_journal(&self) -> Result<()> {
        let site = Site::locate(self.tmp.path(), &self.row)?;
        let task = self.tmp.path().join("cache/9");
        // 根据原始 FD 写出 V5 真实字段；新目录即使放回相同内容也不能复用这个身份。
        let proof = json!({"id":9,"sha":self.row.plan_sha256,"task":object_identity(&open_existing(&task)?)?,
            "games":object_identity(&open_existing(&self.tmp.path().join("Game"))?)?,"game":object_identity(&site.source()?)?,
            "candidate":{"inode":object_identity(&site.root)?},"receipt":{"file":object_identity(&site.receipt()?)?}});
        sample(&task.join("deploy.json"), &serde_json::to_vec(&proof)?)?;
        Ok(())
    }
}

#[test]
fn v5_requires_the_original_deployment_proof() -> Result<()> {
    isolated!(v5_requires_the_original_deployment_proof);
    let mut f = Fixture::new()?;
    f.legacy()?;
    // 固定库已初始化，但未归档的旧安装仍须证明原本体归属。
    assert!(f.uninstall().is_err());
    assert_eq!(f.remaining()?, (1, 0, 1));
    f.old_journal()?;
    // 收据不在本体内，换绑本体后它仍完全正确，只有部署日志能发现差异。
    let saved = f.root().join("kept");
    relocate(&f.body(), &saved)?;
    fs::create_dir(f.body())?;
    assert!(f.uninstall().is_err());
    fs::remove_dir(f.body())?;
    relocate(&saved, &f.body())?;
    f.uninstall()?;
    assert_eq!(f.remaining()?, (0, 0, 1));
    Ok(())
}

#[test]
fn completed_legacy_migration_only_accepts_the_original_body() -> Result<()> {
    let mut f = Fixture::new()?;
    f.legacy()?;
    f.old_journal()?;
    let site = Site::locate(f.tmp.path(), &f.row)?;
    let receipt = site.receipt()?;
    let task = open_existing(&f.tmp.path().join("cache/9"))?;
    let games = open_existing(&f.tmp.path().join("Game"))?;
    let legacy = LegacySite { root: &site.root, receipt: &receipt, task: &task, games: &games };
    let origin = (f.tmp.path(), &site.data);
    let db = f.db.read_connection()?;
    let tag = body_id(&site.root, &site.source()?)?.expect("夹具卷支持出生时间");
    assert_eq!(legacy.migration_body((db, &f.row), origin)?, Some(tag));
    // 收据仍固定在原父目录；正文字节相同也不能继承旧部署的删除授权。
    relocate(&f.body(), &f.root().join("owned"))?;
    fs::create_dir(f.body())?;
    assert!(legacy.migration_body((db, &f.row), origin).is_err());
    Ok(())
}

#[test]
// 配置位置故意保持原样，以覆盖迁移崩溃后仍需使用同一数据库的情形。
fn migration_cannot_bless_a_replacement_even_when_config_has_not_moved() -> Result<()> {
    let mut f = Fixture::new()?;
    let data = open_existing(f.tmp.path())?;
    let mut bindings = Rebind::capture(f.tmp.path(), &data, &data)?;
    let staged = tempfile::tempdir()?;
    let target = staged.path().join("Game/9/游戏");
    fs::create_dir_all(&target)?;
    // 把新卷目录留空；在考虑目的地之前就必须识别旧卷上的替代品并拒绝发证。
    relocate(&f.body(), &f.root().join("owned"))?;
    fs::create_dir(f.body())?;
    sample(&f.body().join("keep"), b"external")?;
    let parent = open_existing(&staged.path().join("Game/9"))?;
    assert!(bindings.source(&f.body(), &parent).is_err());
    assert_eq!(f.remaining()?, (1, 0, 1));
    expect_file(f.body().join("keep"), b"external")?;
    Ok(())
}
