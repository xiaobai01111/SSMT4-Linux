//! 每个用例在临时根中检验归属证明，正文、用户数据和隔离项各有独立哨兵。

use super::*;
use crate::{
    UiIssue,
    server::migoto::dx12_deployment::{self, Mode},
};
use std::{env, fs, os::unix::fs::symlink};

const SLOT: &str = "42";

fn code(error: io::Error) -> &'static str {
    UiIssue::from_io(&error).expect("结构化清理结果").code
}

fn fixture() -> io::Result<(tempfile::TempDir, File)> {
    // 保持父目录句柄与临时根同寿命，测试期间不会误用同名的目录。
    let temp = tempfile::tempdir()?;
    let parent = File::open(temp.path())?;
    Ok((temp, parent))
}

fn write_fixture(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    let path = path.as_ref();
    let written = fs::write(path, bytes);
    written.map_err(|error| io::Error::new(error.kind(), format!("写入夹具 {}：{error}", path.display())))
}

fn expect_file(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    let path = path.as_ref();
    let actual = fs::read(path)?;
    assert_eq!(actual, bytes, "{}", path.display());
    Ok(())
}

fn move_fixture(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let (from, to) = (from.as_ref(), to.as_ref());
    let moved = fs::rename(from, to);
    moved.map_err(|error| io::Error::new(error.kind(), format!("移动夹具 {} → {}：{error}", from.display(), to.display())))
}

// 原始凭据不包含失败后残留在私有正文之外的条目。
fn install(parent: &File) -> io::Result<File> {
    stage(parent, SLOT, |ready| {
        let importer = child(ready, "Importer".as_ref())?;
        write_fixture(descriptor(&importer).join("d3dx.ini"), b"issued ini")?;
        write_fixture(descriptor(ready).join("deployment.json"), b"{}")
    })?;
    directory(parent, SLOT)
}

fn expect_kept(parent: &File, installed: &File) {
    let result = retire(parent, SLOT, Some(installed));
    assert_eq!(code(result.unwrap_err()), "MIGOTO_DEPLOYMENT_KEPT");
}

fn detached_fixture(slot: Slot<'_>, installed: &File) -> io::Result<(State, Marks)> {
    // 按生产顺序开始撤销，隔离之后的故障不走正式名字的清理分支。
    let mut state = load(slot, Some(installed))?.expect("已发布");
    let marks = state.detach(slot)?;
    Ok((state, marks))
}

#[test]
fn failed_builder_does_not_claim_unknown_staging_entries() -> io::Result<()> {
    let (temp, parent) = fixture()?;
    let failed = stage(&parent, SLOT, |ready| {
        write_fixture(descriptor(ready).join("../unknown"), b"foreign")?;
        Err(io::Error::other("builder failed"))
    });
    assert!(failed.unwrap_err().to_string().contains("builder failed"));
    // 失败前留在暂存区的未知正文不可成为清理目标。
    let workspace = names(&parent)?.into_iter().find(|name| name.starts_with(".deploy-")).expect("保留的暂存目录");
    expect_file(temp.path().join(workspace).join("unknown"), b"foreign")?;
    assert!(!temp.path().join(SLOT).try_exists()?);
    Ok(())
}

#[test]
fn legacy_receipt_and_missing_or_modified_proof_keep_originals() -> io::Result<()> {
    let (temp, parent) = fixture()?;
    // 旧回执即使提供貌似可用的叶名，也不授予删除权。
    let legacy = child(&parent, "41".as_ref())?;
    let receipt = temp.path().join("41/deployment.json");
    let forged = br#"{"installed":["keep.txt"],"bridgeOutputs":[]}"#;
    write_fixture(&receipt, forged)?;
    write_fixture(temp.path().join("41/keep.txt"), b"foreign")?;
    assert_eq!(code(retire(&parent, "41", Some(&legacy)).unwrap_err()), "MIGOTO_DEPLOYMENT_KEPT");
    expect_file(temp.path().join("41/keep.txt"), b"foreign")?;
    // 拒绝后原回执也要保留，不能只保留它声称的用户文件。
    expect_file(receipt, forged)?;

    let installed = install(&parent)?;
    let proof = temp.path().join(CONTROL).join(SLOT).join(proof::NAME);
    // 正文既不能替代密封内容，证明丢失也不能降级为旧回执。
    write_fixture(&proof, b"{}")?;
    assert_eq!(code(verify(&parent, SLOT, Some(&installed)).unwrap_err()), "MIGOTO_DEPLOYMENT_KEPT");
    fs::remove_file(proof)?;
    expect_kept(&parent, &installed);
    expect_file(temp.path().join("42/Importer/d3dx.ini"), b"issued ini")?;
    Ok(())
}

#[test]
fn name_reuse_does_not_transfer_ownership_even_with_identical_bytes() -> io::Result<()> {
    let (temp, parent) = fixture()?;
    let original = install(&parent)?;
    // 只改名保留原目录，确保测试以替换身份而不是不同内容失败。
    let replacement = temp.path().join(SLOT);
    move_fixture(&replacement, temp.path().join("renamed"))?;
    fs::create_dir_all(replacement.join("Importer"))?;
    write_fixture(replacement.join("deployment.json"), b"{}")?;
    write_fixture(replacement.join("Importer/d3dx.ini"), b"issued ini")?;
    // 既不能改走旧描述符，也不能让新打开的同名目录继承证明。
    expect_kept(&parent, &original);
    expect_kept(&parent, &directory(&parent, SLOT)?);
    expect_file(replacement.join("Importer/d3dx.ini"), b"issued ini")?;
    expect_file(temp.path().join("renamed/Importer/d3dx.ini"), b"issued ini")?;
    Ok(())
}

#[test]
fn edited_leaf_or_added_real_mod_directory_prevents_any_retirement() -> io::Result<()> {
    let (temp, parent) = fixture()?;
    let installed = install(&parent)?;
    let ini = temp.path().join("42/Importer/d3dx.ini");
    write_fixture(&ini, b"player-edit")?;
    expect_kept(&parent, &installed);
    expect_file(&ini, b"player-edit")?;
    // 还原原字节后，额外的真实目录本身也足以拒绝整批撤销。
    write_fixture(&ini, b"issued ini")?;
    let mod_dir = temp.path().join("42/Importer/Mods");
    // 真目录不是部署时发出的工作区链接，即使使用同一个叶名也不应处理。
    fs::create_dir(&mod_dir)?;
    write_fixture(mod_dir.join("keep.ini"), b"player mod")?;
    expect_kept(&parent, &installed);
    expect_file(mod_dir.join("keep.ini"), b"player mod")?;
    expect_file(ini, b"issued ini")?;
    Ok(())
}

#[test]
fn detached_body_and_interrupted_leaf_are_discoverable_and_resume() -> io::Result<()> {
    let (temp, parent) = fixture()?;
    let installed = install(&parent)?;
    let slot = (&parent, SLOT);
    let (state, _) = detached_fixture(slot, &installed)?;
    assert!(!temp.path().join(SLOT).try_exists()?);
    // 正式目录已经移开，下面只通过私有槽内持有的句柄模拟中断。
    // 留下刚隔离但还没解除的叶子，模拟真实改名之后的进程中断。
    let path = "Importer/d3dx.ini";
    let index = state.proof.entries.keys().position(|key| key == path).expect("已签发 INI");
    let body = state.body.as_ref().expect("已隔离");
    renameat_with(body, path, &state.anchor, format!("{LEAF}{index}").as_str(), RenameFlags::NOREPLACE)?;
    state.sync_move(&directory(body, "Importer")?)?;
    drop(state);
    // 正式名字缺失并不代表可重新部署；重试必须先接续原隔离正文。
    assert!(pending(&parent, SLOT)?);
    assert!(verify(&parent, SLOT, None)?);
    assert!(stage(&parent, SLOT, |_| Ok(())).is_err());
    retire(&parent, SLOT, None)?;
    retire(&parent, SLOT, None)?;
    assert!(!pending(&parent, SLOT)?);
    assert!(!verify(&parent, SLOT, None)?);
    Ok(())
}

#[test]
fn mutation_after_detach_stops_cleanup_and_preserves_replacement() -> io::Result<()> {
    let (_temp, parent) = fixture()?;
    let installed = install(&parent)?;
    let slot = (&parent, SLOT);
    let (state, marks) = detached_fixture(slot, &installed)?;
    let body = descriptor(state.body.as_ref().expect("已隔离"));
    move_fixture(body.join("Importer/d3dx.ini"), body.join("original"))?;
    write_fixture(body.join("Importer/d3dx.ini"), b"replacement")?;
    assert!(state.finish(slot, marks).is_err());
    // 即使只剩私有隔离名，替代文件和原文件都不能被重试误删。
    let isolated = anchor(slot)?;
    let path = descriptor(&isolated);
    expect_file(path.join("body/Importer/d3dx.ini"), b"replacement")?;
    expect_file(path.join("body/original"), b"issued ini")?;
    assert_eq!(code(retire(&parent, SLOT, None).unwrap_err()), "MIGOTO_CLEANUP_PARTIAL");
    Ok(())
}

#[test]
fn wwmi_dx12_retirement_unlinks_all_references_without_touching_targets() -> io::Result<()> {
    let (temp, data) = fixture()?;
    let parent = child(&child(&child(&data, "3DMigoto".as_ref())?, "dx12".as_ref())?, SLOT.as_ref())?;
    let outside = tempfile::tempdir()?;
    write_fixture(outside.path().join("original"), b"untouched")?;
    let mode = Mode::WwmiDx12;
    stage(&parent, mode.folder(), |ready| {
        // 每条引用都指向真实目标，以验证撤销解除的是链接而不是目标。
        for link in ["wwmiDx12Files", "wwmiCoreDirectory", "reshadeLibrary"] {
            symlink(outside.path(), descriptor(ready).join(link))?;
        }
        write_fixture(descriptor(ready).join("deployment.json"), b"{}")
    })?;
    // 三个链接共用目标，成功撤销后目标文件仍须原样存在。
    dx12_deployment::undeploy(temp.path(), SLOT, mode)?;
    assert!(optional(directory(&parent, mode.folder()))?.is_none());
    assert!(!pending(&parent, mode.folder())?);
    expect_file(outside.path().join("original"), b"untouched")?;
    Ok(())
}

#[test]
fn signed_dx11_worker_stage_receives_proof_before_publication() -> io::Result<()> {
    let Some(library) = env::var_os("SSMT4_TEST_XXMI_DIR") else { return Ok(()) };
    // 有签名夹具时必须运行真实工作器，不能以只构建本地正文替代。
    if env::var_os("SSMT4_RUNTIME_NODE").is_none() {
        return Err(io::Error::other("签名 DX11 跨进程测试需要 SSMT4_RUNTIME_NODE"));
    }
    let (temp, data) = fixture()?;
    let package = temp.path().join("package");
    fs::create_dir_all(package.join("Core"))?;
    write_fixture(package.join("d3dx.ini"), b"[Loader]\n")?;
    write_fixture(package.join("Core/base.ini"), b"[Constants]\n")?;
    let bridge = temp.path().join("bridge.exe");
    write_fixture(&bridge, b"bridge")?;
    let mods = temp.path().join("Game/42/Mod");
    fs::create_dir_all(&mods)?;
    write_fixture(mods.join("keep.ini"), b"user mod")?;
    let request = json!({"dataDir": temp.path(), "taskId": SLOT,
        "options": {"packageDirectory": package, "libraryDirectory": Path::new(&library), "executable": bridge},
        "deployment": {"importerId": "efmi"}});
    install_dx11(temp.path(), SLOT, &request)?;
    let parent = directory(&data, "3DMigoto")?;
    let installed = directory(&parent, SLOT)?;
    // Bridge 看见用户 Mod 的引用，但正文与其证明由宿主发布。
    expect_file(descriptor(&installed).join("Importer/Mods/keep.ini"), b"user mod")?;
    assert!(verify(&parent, SLOT, Some(&installed))?);
    retire(&parent, SLOT, Some(&installed))?;
    expect_file(mods.join("keep.ini"), b"user mod")?;
    expect_file(package.join("d3dx.ini"), b"[Loader]\n")?;
    Ok(())
}
