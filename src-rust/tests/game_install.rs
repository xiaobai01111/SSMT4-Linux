//! 使用生产宿主、正式 HTTP 范围服务和临时 HOME；不安装到运行测试的用户目录。

use std::process::Command;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures");

fn scenario(name: &str) {
    let mut runner = if matches!(name, "external-access" | "external-launcher") && rustix::process::geteuid().is_root() {
        // 仅降权这个夹具的子进程：root 的 DAC 能力会绕过真实权限故障。
        let mut command = Command::new("setpriv");
        command.args(["--bounding-set=-dac_override,-dac_read_search", "--", "python3"]);
        command
    } else {
        Command::new("python3")
    };
    // 禁止 Python 在共用夹具目录写字节码；用例文件和本次 Cargo 构建的宿主均走同一入口。
    let status =
        runner.arg("-B").arg(FIXTURES).args(["game.cases", name, env!("CARGO_BIN_EXE_ssmt4-linux")]).status().expect("启动游戏安装场景");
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
fn external_native_entry_uses_saved_profile_and_rechecks_the_original_disk() {
    scenario("external-native");
}

#[test]
fn external_access_failures_preserve_binding_and_pending_update() {
    scenario("external-access");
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

// 实际发布的默认目标决定支持路径；游戏本体和传输均使用隔离夹具。
#[test]
fn external_update_covers_all_shipped_games() {
    scenario("update-shipped-games");
}

#[test]
fn external_update_patcher_pak_rejects_a_mirror_that_ignores_range() {
    scenario("update-patcher-pak-ignores-range");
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

// 旧宿主误封存的子任务仍应保留原父任务、冻结选择和暂停意图。
#[test]
fn renumbered_game_download_recovers_a_frozen_paused_task() {
    scenario("pause-renumber");
}

// 同卷改号后的向导介质可以继续校验，但不能消耗用户的执行确认。
#[test]
fn renumbered_installer_recovers_without_starting_the_wizard() {
    scenario("installer-renumber");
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

#[test]
fn recovery_contention_during_install_publication() {
    scenario("recovery-during-install");
}

#[test]
fn recovery_contention_during_uninstall_isolation() {
    scenario("recovery-during-uninstall");
}

#[test]
fn recovery_contention_blocks_installer_until_backup_writer_exits() {
    scenario("install-during-recovery");
}

// 递归清空中断后换入同名目录；重试的删除权只能属于原安装。
#[test]
fn interrupted_recursive_uninstall_never_deletes_a_replacement() {
    scenario("uninstall-partial");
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

// 验证回执按游戏、安装代次和本轮运行查询，不推进可信恢复头。
#[test]
fn recovery_verification_reports_only_its_current_installation_and_run() {
    scenario("recovery-verification");
}

#[test]
fn managed_repair_sophon_only_downloads_missing_members() {
    scenario("repair-sophon");
}

#[test]
fn managed_repair_patcher_pak_downloads_only_the_selected_range() {
    scenario("repair-packed");
}

#[test]
fn managed_repair_preserves_verified_rules_without_reviving_disabled_files() {
    scenario("repair-overlays");
}

#[test]
fn managed_repair_rejects_changed_file_identity_and_missing_evidence() {
    scenario("repair-conflicts");
}

#[test]
fn managed_repair_recognizes_a_confirmed_updated_release_without_reviving_retired_files() {
    scenario("repair-retired");
}

#[test]
fn managed_repair_cancels_and_explicitly_resumes_after_restart() {
    scenario("repair-restart");
}

#[test]
fn managed_repair_does_not_treat_official_installer_as_body_evidence() {
    scenario("repair-publisher");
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
    assert!(status.success(), "游戏场景 {name} 失败：{status}");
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

// 需要调用者提供独立的 X 显示器；受控本地子进程不需要 Wine 或下载运行时。
#[test]
#[ignore = "需要专用 DISPLAY 和相同的 SSMT4_WIZARD_TEST_DISPLAY"]
fn interrupted_installer_without_receipt_is_not_replayed() -> std::io::Result<()> {
    fixture_case("game.wizard_receipt")
}
