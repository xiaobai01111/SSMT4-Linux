use super::*;
use crate::server::game_install::{layout, registry};
use anyhow::Context;
use std::os::unix::fs::symlink;

// 使用足以识别的 3DMigoto 节，而不是任意带 INI 扩展名的文件。
pub(super) const MOD_INI: &str = "[TextureOverrideExample]\nhash = 12345678\n";

pub(super) fn fixture(root: &Path, name: &str, body: &str) -> io::Result<()> {
    let path = root.join(name);
    fs::create_dir_all(path.parent().expect("fixture parent"))?;
    let written = fs::write(&path, body);
    written.map_err(|error| io::Error::new(error.kind(), format!("写入夹具 {}：{error}", path.display())))
}

#[test]
fn local_mods_migration_preserves_tree_and_ignores_non_mod_inis() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    // 覆盖普通配置与上游 DISABLED 前缀，不让仅有扩展名的条目成为卸载目标。
    fixture(root, "Mods/Model/a.ini", MOD_INI)?;
    fixture(root, "Mods/Model/textures/reference.dds", "texture")?;
    fixture(root, "Mods/loose.ini", MOD_INI)?;
    fixture(root, "Mods/Not A Mod/settings.ini", "[General]\ncolor = 4")?;
    fixture(root, "Mods/DISABLED_old/a.ini", MOD_INI)?;
    symlink("Model", root.join("Mods/Linked"))?;
    let task = File::open(root)?;
    let before = scan(&Roots::resolve(&task, false)?)?;
    let model = before.values().find(|entry| entry.entry.name == "Model").expect("recognized package");
    let id = model.entry.id.clone();
    assert_eq!(before.len(), 2);
    assert!(before.values().any(|entry| !entry.entry.actionable));
    // 改名不会改变选择的目录身份；资源和 INI 必须一起移动。
    let roots = Roots::resolve(&task, true)?;
    apply(&roots, scan(&roots)?, (vec![id.clone()], Action::Disable))?;
    // 核对嵌套纹理也随包移动，而非只处理首个 INI。
    assert_eq!(fs::read_to_string(root.join(".Mod/Model/textures/reference.dds"))?, "texture");
    assert!(!root.join("Mod/Model").exists());
    apply(&roots, scan(&roots)?, (vec![id], Action::Enable))?;
    assert_eq!(fs::read_to_string(root.join("Mod/Model/a.ini"))?, MOD_INI);
    assert_eq!(fs::read_to_string(root.join("Mod/loose.ini"))?, MOD_INI);
    Ok(())
}

#[test]
fn local_mods_require_the_current_managed_receipt() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../databases/baselines/V1__launcher.sql"))?;
    let registered = db.execute(
        "INSERT INTO game_installations (game_id,job_id,folder,channel,quality,version,entry,plan_sha256)
         VALUES ('game',42,'Mod','test','test','1','Game.exe',printf('%064d',0))",
        [],
    );
    registered.context("登记受管 Mod 冲突夹具")?;
    let task = data.path().join("Game/42");
    // 正文故意与启用目录同名；必须先核实收据，再判断重名冲突。
    fixture(&task, "Mod/body.ini", MOD_INI)?;
    let directory = File::open(&task)?;
    let mut receipt = registry::lookup(&db, "game")?.expect("registered fixture");
    let resolve = || registered_workspace_with(&db, (data.path(), ("game", "42")), LOCAL_ROOTS);
    let assert_unverified = || assert!(crate::UiIssue::from_io(&resolve().unwrap_err()).is_none());
    // 收据缺失、来自上一代任务或记录了不同的正文，都不能作为归属凭据。
    assert_unverified();
    for (job, folder) in [(41, "Mod"), (42, "Body")] {
        receipt.job_id = job;
        receipt.folder = folder.into();
        task_cache::save(&directory, layout::RECEIPT.as_ref(), &receipt)?;
        assert_unverified();
    }
    receipt.folder = "Mod".into();
    task_cache::save(&directory, layout::RECEIPT.as_ref(), &receipt)?;
    assert_body_conflict(&resolve().unwrap_err());
    Ok(())
}

pub(super) fn assert_body_conflict(error: &io::Error) {
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    let issue = crate::UiIssue::from_io(error).expect("body conflict has a translatable business error");
    assert_eq!(issue.code, BODY_CONFLICT);
    assert!(issue.params.is_empty());
}

#[test]
fn local_mods_uninstall_removes_only_copies_with_the_selected_identity() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let roots = Roots::resolve(&File::open(root)?, true)?;
    // 同名的独立手放目录没有收据，不能因一个选中项同时移除。
    for state in ["Mod", ".Mod"] {
        fixture(root, &format!("{state}/same/example.ini"), MOD_INI)?;
        fixture(root, &format!("{state}/same/{RECEIPT}"), r#"{"id":"same","name":"Name"}"#)?;
        fixture(root, &format!("{state}/unrelated/example.ini"), MOD_INI)?;
    }
    let listed = scan(&roots)?;
    assert_eq!(listed.len(), 3);
    assert!(listed["package:same"].entry.enabled);
    apply(&roots, listed, (vec!["package:same".into()], Action::Uninstall))?;
    for state in ["Mod", ".Mod"] {
        assert!(!root.join(state).join("same").exists());
        assert_eq!(fs::read_to_string(root.join(state).join("unrelated/example.ini"))?, MOD_INI);
    }
    Ok(())
}

#[test]
fn local_mods_do_not_merge_legacy_roots_or_overwrite_packages() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fixture(root, "Mods/keep.ini", MOD_INI)?;
    fixture(root, "Mod/keep.ini", "existing")?;
    let task = File::open(root)?;
    let conflict = Roots::resolve(&task, true);
    assert!(conflict.is_err());
    assert_eq!(fs::read_to_string(root.join("Mods/keep.ini"))?, MOD_INI);
    assert_eq!(fs::read_to_string(root.join("Mod/keep.ini"))?, "existing");
    let backup = fs::rename(root.join("Mods"), root.join("backup"));
    backup?;
    // 旧根冲突解除后，仍不能用启用副本覆盖同名禁用目录。
    fixture(root, "Mod/collision/a.ini", MOD_INI)?;
    fixture(root, ".Mod/collision/a.ini", "[Constants]\nvalue = 2")?;
    let roots = Roots::resolve(&task, true)?;
    let listed = scan(&roots)?;
    let active = listed.values().find(|entry| entry.entry.enabled).expect("active mod");
    let id = active.entry.id.clone();
    assert!(apply(&roots, listed, (vec![id], Action::Disable)).is_err());
    // 拒绝移动后启用包不能只剩旧的禁用副本。
    assert_eq!(fs::read_to_string(root.join("Mod/collision/a.ini"))?, MOD_INI);
    Ok(())
}

// 真实压缩包必须完整解码，且下载与本地压缩导入共用禁用位置。
#[test]
fn local_mods_archive_is_published_only_to_disabled_root() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let roots = Roots::resolve(&File::open(temp.path())?, true)?;
    ArchivePackage::downloaded(("candidate".into(), "Example".into(), 10), (mod_zip()?, ArchiveFormat::Zip)).publish(&roots, || Ok(()))?;
    let visible = scan(&roots)?;
    // 即使从某个版本重新下载，受管回执仍标记在禁用目录。
    assert!(!visible["package:candidate"].entry.enabled);
    assert!(!temp.path().join("Mod/candidate").exists());
    let decoded = fs::read_to_string(temp.path().join(".Mod/candidate/Nested/model.ini"))?;
    assert_eq!(decoded, MOD_INI);
    assert!(has_archive_receipt(&roots, "candidate", 10)?);
    assert!(!has_archive_receipt(&roots, "candidate", 11)?);
    assert!(!has_archive_receipt(&roots, "other", 10)?);
    // 取消和重试不能覆盖同附件旧收据，也不能认领旧任务。
    let duplicate = ArchivePackage::downloaded(("candidate".into(), "Other".into(), 11), (mod_zip()?, ArchiveFormat::Zip));
    assert!(duplicate.publish(&roots, || panic!("duplicate must not enter publishing")).is_err());
    Ok(())
}

#[test]
fn local_mods_cancel_at_publication_leaves_no_package() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let roots = Roots::resolve(&File::open(temp.path())?, true)?;
    let package = ArchivePackage::downloaded(("nexus-2-3".into(), "Example".into(), 11), (mod_zip()?, ArchiveFormat::Zip));
    // 中心作出取消决策时正文已经校验，但正式叶名和收据仍不可见。
    let result = package.publish(&roots, || {
        assert!(!has_archive_receipt(&roots, "nexus-2-3", 11)?);
        Err(io::Error::from(io::ErrorKind::Interrupted))
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert!(scan(&roots)?.is_empty());
    // 同时核对目录项，防止扫描隐藏了未清理的暂存文件。
    assert!(fs::read_dir(temp.path().join(INACTIVE))?.next().is_none());
    assert!(!has_archive_receipt(&roots, "nexus-2-3", 11)?);
    Ok(())
}

pub(super) fn mod_zip() -> anyhow::Result<archive::Volume> {
    use zip::{ZipWriter, write::SimpleFileOptions};
    // 模拟带有包装目录的附件；安装不应压平 INI 的相对路径。
    let mut archive = ZipWriter::new(tempfile::tempfile()?);
    archive.start_file("Nested/model.ini", SimpleFileOptions::default())?;
    archive.write_all(MOD_INI.as_bytes())?;
    // 从真实解码器处理的包装返回大小，不使用空文件替代下载。
    let file = archive.finish()?;
    let length = file.metadata()?.len();
    Ok(archive::Volume { file, length, name: "mod.zip".to_owned() })
}
