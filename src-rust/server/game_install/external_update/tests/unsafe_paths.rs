//! 安全性用例保留不同目录 inode，外部哨兵必须在每条拒绝路径中不变。

use super::*;
use std::os::unix::fs::symlink;

#[test]
fn refuses_linked_leaves_and_unsafe_ancestors() -> io::Result<()> {
    let (tree, root) = temp_root()?;
    let outside = tempfile::tempdir()?;
    let body = tree.path().join("body");
    let target = body.join("game.exe");
    let outside_file = outside.path().join("game.exe");
    let plan = plan(vec![asset("body/game.exe", b"new")]);
    // 根外有可读的同名文件，拒绝不是因为文件丢失。
    source(&outside_file, b"untouched")?;
    symlink(outside.path(), &body)?;
    assert!(scan(&root, &plan, &mut |_, _, _, _, _| {}).is_err());
    fs::remove_file(&body)?;
    fs::create_dir(&body)?;
    // 不仅禁止中间链接，已存在的叶链接也不能被误判为普通更新目标。
    symlink(&outside_file, &target)?;
    assert!(scan(&root, &plan, &mut |_, _, _, _, _| {}).is_err());
    fs::remove_file(&target)?;
    fs::hard_link(&outside_file, &target)?;
    assert!(scan(&root, &plan, &mut |_, _, _, _, _| {}).is_err());
    fs::remove_file(&target)?;
    // 判定祖先权限早于缺失叶子，不能向其他用户可改名的子树写入。
    fs::set_permissions(&body, fs::Permissions::from_mode(0o777))?;
    assert!(scan(&root, &plan, &mut |_, _, _, _, _| {}).is_err());
    expect_bytes(&outside_file, b"untouched")?;
    Ok(())
}

#[test]
fn missing_path_does_not_authorize_new_file_or_replaced_ancestor() -> io::Result<()> {
    let (tree, root) = temp_root()?;
    let parent = tree.path().join("content");
    fs::create_dir(&parent)?;
    let plan = plan(vec![asset("content/game.exe", b"new")]);
    let delta = scan(&root, &plan, &mut |_, _, _, _, _| {})?;
    let competitor = parent.join("game.exe");
    // 预览后占用的叶子不能被当成追加以前就有的文件。
    source(&competitor, b"mine")?;
    let staged = staged(b"new")?;
    let change = &delta.changes[0];
    assert!(publish((&root, TOKEN), &plan, (change, &staged)).is_err());
    expect_bytes(&competitor, b"mine")?;
    // 同名新目录即使确实没有该文件，也不继承原目录上的缺失证据。
    move_fixture(&parent, &tree.path().join("moved"))?;
    fs::create_dir(&parent)?;
    assert!(publish((&root, TOKEN), &plan, (change, &staged)).is_err());
    assert!(!parent.join("game.exe").exists());
    Ok(())
}
