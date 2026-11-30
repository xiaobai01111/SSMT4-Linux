//! 用真实暂存、发布和重开操作构造断点；
//! 夹具不会伪造缓存记录或直接修改数据库。

use super::*;
use crate::server::resource_updater::{
    game::versions,
    tests::{installation, reopen},
};
use serde_json::json;
use std::fs;

// 每次移动都保留 inode，才能区分原目录放回和新建的同名目录。
fn relocate(from: &Path, to: &Path) -> io::Result<()> {
    let moved = fs::rename(from, to);
    moved.map_err(|e| io::Error::new(e.kind(), format!("移动夹具 {} 到 {}：{e}", from.display(), to.display())))
}

// 普通夹具文件不经过游戏发布器，以模拟缓存之外的用户文件和中断的写入。
fn fixture(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let written = fs::write(path, bytes);
    written.map_err(|e| io::Error::new(e.kind(), format!("写入夹具 {}：{e}", path.display())))
}

#[test]
fn refuses_redirected_partial_stage() -> io::Result<()> {
    let (temp, resource) = installation()?;
    let store = reopen(&resource)?;
    let cache = store.disk.cache()?;
    let outside = temp.path().join("keep");
    fs::create_dir(&outside)?;
    let sentinel = outside.join("user-file");
    fixture(&sentinel, b"keep")?;
    let stage = temp.path().join("cache/resource").join(STAGE);
    std::os::unix::fs::symlink(&outside, &stage)?;
    // 拒绝回收既不能删除链接本身，也不能碰链接指向的无关正文。
    assert!(recover(None, &cache).is_err());
    assert!(stage.is_symlink());
    let contents = fs::read(sentinel)?;
    assert_eq!(contents, b"keep");
    Ok(())
}

const FILES: [(&str, &[u8]); 3] = [
    ("sources.toml", b"type='game'\nid='demo'\ngame='Demo'\nversion=7\n[entrypoints]\ncatalog='manifests/index.json'\nicon='icon.png'\n"),
    ("icon.png", b"\x89PNG\r\n\x1a\n"),
    ("manifests/index.json", b"{}"),
];

// 描述符和可下载的正文来自同一份夹具；若名称有误，报告具体缺失项。
fn payload(item: &DataFile) -> io::Result<Vec<u8>> {
    FILES
        .iter()
        .find(|(path, _)| *path == item.path)
        .map(|(_, bytes)| bytes.to_vec())
        .ok_or_else(|| invalid(format!("夹具中缺少交付项：{}", item.path)))
}

// 用真实文件大小和摘要生成清单，夹具也要通过生产描述符解析。
fn candidate() -> io::Result<Candidate> {
    let files: Vec<_> = FILES
        .iter()
        .map(|(path, bytes)| {
            json!({
                "path": path, "size": bytes.len(), "sha256": model::digest(bytes)
            })
        })
        .collect();
    let bytes = serde_json::to_vec(&json!({
        "schema": 1, "type": "game", "id": "demo", "files": files
    }))?;
    Candidate::new("Demo".into(), bytes)
}

// 使用生产交付协议停在两个可达断点：已提交 READY，
// 或已发布 DONE 但尚未写数据库。
fn interrupted_installation(published: bool) -> io::Result<(tempfile::TempDir, std::path::PathBuf)> {
    let (temp, resource) = installation()?;
    let mut store = reopen(&resource)?;
    let c = candidate()?;
    let live = Live { root: &store.disk.games()?, cache: &store.disk.cache()? };
    let (staged, _) = live.stage_package(&c, payload, false)?;
    if published {
        live.publish(&staged, &c, false)?;
    }
    // 两种断点都尚未登记。归还路径而不归还 Store，使下一次访问重新取得锁。
    assert!(versions(&mut store.db)?.is_empty());
    Ok((temp, resource))
}

// 重开同一路径而不执行播种，数据库内容必须来自留存的交付点。
fn resume_delivery(published: bool) -> io::Result<()> {
    let (temp, resource) = interrupted_installation(published)?;
    let cache = temp.path().join("cache/resource");
    let marker = if published { DONE } else { READY };
    assert!(cache.join(marker).is_dir());
    assert!(!resource.join("Game").join(marker).exists());
    // 上次下载的半成品也可能还在，但它不是已经校验的就绪点。
    fs::create_dir(cache.join(STAGE))?;
    fixture(&cache.join(STAGE).join("partial"), b"unfinished")?;
    fs::create_dir(cache.join(".game-stage-unrelated"))?;
    let mut resumed = reopen(&resource)?;
    assert_eq!(versions(&mut resumed.db)?, [("Demo".into(), super::super::GameVersion::Legacy(7))].into());
    assert_eq!(files::folders(&resumed.disk.games()?)?, ["Demo"]);
    assert!(resource.join("Game/Demo").join(DESCRIPTOR).is_file());
    // 只清理三个保留名，同前缀的无关目录须留给用户。
    for name in [STAGE, READY, DONE] {
        assert!(!cache.join(name).exists());
    }
    assert!(cache.join(".game-stage-unrelated").is_dir());
    Ok(())
}

#[test]
fn reopen_completes_delivery_and_registration_without_seeding() -> io::Result<()> {
    resume_delivery(false)?;
    resume_delivery(true)
}

#[test]
fn cache_checks_ready_and_done_members_against_the_package() -> io::Result<()> {
    use crate::server::{
        cache_management::{Inventory, Usage},
        resource_updater::cache_scan,
    };
    for (published, name) in [(false, READY), (true, DONE)] {
        let (temp, _) = interrupted_installation(published)?;
        let cache = temp.path().join("cache");
        let marker = cache.join("resource").join(name);
        fixture(&marker.join("unregistered.png"), b"other")?;
        let mut inventory = Inventory::default();
        cache_scan(&cache, &mut inventory)?;
        let checked = inventory.entries.iter().filter(|entry| entry.path.starts_with(&marker));
        let names: Vec<_> = checked
            .map(|entry| {
                assert_eq!(entry.claim.usage, Usage::RecoveryRequired);
                entry.path.strip_prefix(&marker).unwrap().to_owned()
            })
            .collect();
        // 目录本身加目的地、交付单及其登记的三份正文。无归属的旁文件交给未知项盘点。
        assert_eq!(names.len(), 6);
        assert!(names.contains(&Path::new("icon.png").to_owned()));
        assert!(!names.contains(&Path::new("unregistered.png").to_owned()));
    }
    Ok(())
}

// 同一资源根内也可能替换 Game 子树，
// 日志匹配的是 Game 的目录身份。
fn return_game(return_original: bool) -> io::Result<()> {
    let (temp, resource) = interrupted_installation(false)?;
    let cache = temp.path().join("cache/resource");
    let moved = temp.path().join("original");
    relocate(&resource, &moved)?;
    fs::create_dir(&resource)?;
    assert!(reopen(&resource).is_err());
    assert!(cache.join(READY).is_dir());
    fs::remove_dir(&resource)?;
    relocate(&moved, &resource)?;
    if !return_original {
        relocate(&resource.join("Game"), &temp.path().join("other-game"))?;
        fs::create_dir(resource.join("Game"))?;
    }
    let mut restored = reopen(&resource)?;
    // 两个分支都完成登记和回收，但只有原始目标可以收到 Demo 的正文。
    assert_eq!(resource.join("Game/Demo").exists(), return_original);
    assert_eq!(versions(&mut restored.db)?.contains_key("Demo"), return_original);
    assert!(!cache.join(READY).exists());
    Ok(())
}

#[test]
fn missing_tree_keeps_evidence_and_only_original_game_can_replay() -> io::Result<()> {
    return_game(true)?;
    return_game(false)
}
