//! 模拟两次改名之间的停机，而不是在真实游戏树里杀掉宿主。

use super::*;

fn park(root: &File) -> io::Result<Slots> {
    // 固定槽与生产流程相同；夹具仅替代断电前完成的那次 rename。
    let slots = Slots::reserve(root, TOKEN)?;
    renameat_with(root, "game.exe", &slots.dir, "before-0", RenameFlags::NOREPLACE)?;
    slots.sync(root)?;
    Ok(slots)
}

#[test]
fn replays_parked_original_without_overwriting_a_competitor() -> io::Result<()> {
    let (tree, root, target, plan) = old_game()?;
    let delta = scan(&root, &plan, &mut |_, _, _, _, _| {})?;
    // 模拟宿主重启按持久证据恢复，不重新扫描当时已经缺文件的根。
    let frozen: Delta = serde_json::from_slice(&serde_json::to_vec(&delta)?)?;
    let slots = park(&root)?;
    source(&target, b"concurrent")?;
    let staged = staged(b"new")?;
    let error = publish((&root, TOKEN), &plan, (&frozen.changes[0], &staged)).unwrap_err();
    assert!(error.to_string().contains("before-0"));
    // 冲突既不能覆盖当前名，也不能丢掉已经隔离的原件。
    expect_bytes(&target, b"concurrent")?;
    expect_bytes(&tree.path().join(&slots.name).join("before-0"), b"old")?;
    move_fixture(&target, &tree.path().join("competitor.exe"))?;
    publish((&root, TOKEN), &plan, (&frozen.changes[0], &staged))?;
    verify(&root, &plan, &mut |_, _, _, _, _| {})?;
    finish((&root, TOKEN))?;
    expect_bytes(&tree.path().join("competitor.exe"), b"concurrent")?;
    Ok(())
}

#[test]
fn keeps_the_already_published_inode_on_retry() -> io::Result<()> {
    let (_tree, root, target, plan) = old_game()?;
    let delta = scan(&root, &plan, &mut |_, _, _, _, _| {})?;
    park(&root)?;
    source(&target, b"new")?;
    let published = fs::metadata(&target)?.ino();
    // 不再依赖媒体；已验收的当前文件只需补齐结算，绝不再换 inode。
    let unavailable = staged(b"unavailable")?;
    publish((&root, TOKEN), &plan, (&delta.changes[0], &unavailable))?;
    finish((&root, TOKEN))?;
    publish((&root, TOKEN), &plan, (&delta.changes[0], &unavailable))?;
    assert_eq!(fs::metadata(&target)?.ino(), published);
    Ok(())
}

#[test]
fn invalid_staged_bytes_leave_existing_file_in_place() -> io::Result<()> {
    let (_tree, root, target, plan) = old_game()?;
    let delta = scan(&root, &plan, &mut |_, _, _, _, _| {})?;
    let before = fs::metadata(&target)?.ino();
    // 错误字节与官方目标同长度，只有实际内容验收能挡住发布。
    assert!(publish((&root, TOKEN), &plan, (&delta.changes[0], &staged(b"bad")?)).is_err());
    assert_eq!(fs::metadata(&target)?.ino(), before);
    expect_bytes(&target, b"old")?;
    // 校验失败的暂存可由原计划重写，授权仍以旧文件冻结证据为准。
    publish((&root, TOKEN), &plan, (&delta.changes[0], &staged(b"new")?))?;
    finish((&root, TOKEN))?;
    expect_bytes(&target, b"new")?;
    Ok(())
}
