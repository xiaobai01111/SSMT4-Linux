//! 使用生产宿主、正式 HTTP 范围服务和临时 HOME；不安装到运行测试的用户目录。

use std::process::Command;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures");

fn scenario(name: &str) {
    let status = Command::new("python3")
        .arg("-B")
        .arg(FIXTURES)
        .args(["game.cases", name, env!("CARGO_BIN_EXE_ssmt4-linux")])
        .status()
        .expect("启动游戏安装场景");
    assert!(status.success(), "游戏安装场景 {name}：{status}");
}

// .exe 在普通文件树中只是内容；中文、空格、@ 及空文件须原样发布。
#[test]
fn preserves_tree_without_running_programs() {
    scenario("tree");
}

// 两类导入只使用临时盘。宿主重启、断盘和撤销都不能影响磁盘上的游戏及存档。
#[test]
fn external_directory_keeps_source_and_private_workspace_separate() {
    scenario("external-directory");
}

#[test]
fn external_directory_association_preserves_installed_launcher() {
    scenario("external-launcher");
}

// 对外部文件只允许发布确认过的变更；实际 HTTP 记录区分比对与重复下载。
#[test]
fn external_update_checks_before_applying_to_original_files() {
    scenario("update-files");
}

#[test]
fn external_update_sophon_downloads_only_required_chunks() {
    scenario("update-sophon");
}

#[test]
fn external_update_requires_confirmation_after_disk_or_content_changes() {
    scenario("update-conflict");
}

#[test]
fn external_update_restarts_with_frozen_selection_and_preserves_workspace() {
    scenario("update-restart");
}

// 媒体摘要错误不碰正常文件，手动指定的另一入口也不属于替换清单。
#[test]
fn external_update_refuses_bad_media_without_changing_external_data() {
    scenario("update-integrity");
}

#[test]
fn external_update_preserves_a_corrected_import_entry() {
    scenario("update-corrected");
}

#[test]
fn extracts_byte_split_zip_without_disturbing_other_tasks() {
    scenario("split");
}

// 分别验证真实断电边界和整包摘要正确但拆包成员摘要错误的场景。
#[test]
fn patcher_pak_resumes_partial_merge_without_refetch() {
    scenario("patcher-pak-resume");
}

#[test]
fn patcher_pak_refuses_mismatched_member() {
    scenario("patcher-pak-bad-member");
}

// 跨进程继续应使用旧计划，而不是移动或更新后的资源库。
#[test]
fn resumes_frozen_plan_after_host_restart() {
    scenario("pause");
}

// 成员先于父日志暂停时重启也不准联网；继续的父日志落盘失败不得提前派工。
#[test]
fn network_pause_drains_and_requires_a_committed_resume() {
    scenario("network-pause");
}

#[test]
fn cancel_after_a_network_pause_stops_the_entire_window() {
    scenario("network-cancel");
}

#[test]
fn cancel_drains_writers_before_installation() {
    scenario("cancel");
}

#[test]
fn refuses_occupied_final_location() {
    scenario("occupied");
}

// 在实际 renameat2 系统调用和 SQLite 事务处中断，而不是伪造恢复日志。
#[test]
fn replays_prepared_candidate_before_publication() {
    scenario("before-rename");
}

#[test]
fn replays_registration_without_second_extraction() {
    scenario("after-rename");
}

// 容量按卷检查；正文摘要错误与预检不足是两种不同的终态原因。
#[test]
fn insufficient_disk_refuses_network_io() {
    scenario("space");
}

#[test]
fn bad_member_digest_never_registers() {
    scenario("digest");
}

#[test]
fn changed_verified_inode_never_publishes() {
    scenario("replaced");
}

#[test]
fn read_only_publish_parent_preserves_other_installations() {
    scenario("readonly");
}

// 清除缓存不会抹去新安装校验依据；卸载旧代也不授予删除新代或 Prefix 的权限。
#[test]
fn maintains_installed_files_across_reinstall() {
    scenario("maintenance");
}

// 同一台宿主执行规则、独立校验和离线还原，不能以预览成功代替正文验收。
#[test]
fn applies_and_restores_resource_rules() {
    scenario("rules");
}

#[test]
fn legacy_tree_needs_its_original_checksums() {
    scenario("legacy-verify");
}

// 两个缓存场景都用正式下载宿主，从磁盘和原有游戏维护入口验证结果。
fn fixture_case(name: &str) -> std::io::Result<()> {
    let status = Command::new("python3").arg("-B").arg(FIXTURES).args([name, env!("CARGO_BIN_EXE_ssmt4-linux")]).status()?;
    assert!(status.success(), "游戏缓存场景 {name} 失败：{status}");
    Ok(())
}

// 使用已发布分卷的真实账本区分安装介质、兼容凭据和正式游戏数据。
#[test]
fn cache_inventory_preserves_published_archive_game() -> std::io::Result<()> {
    fixture_case("cache.game_scan")
}

#[test]
fn cache_cleanup_preserves_legacy_verification_and_uninstall() -> std::io::Result<()> {
    fixture_case("cache.game_maintenance")
}

// 强杀发生在已成功登记的一份进程日志进入隔离区之后。相同字节的替代物须保留。
#[test]
fn restarts_retirement_without_claiming_replaced_logs() -> std::io::Result<()> {
    fixture_case("game.retirement_restart")
}
