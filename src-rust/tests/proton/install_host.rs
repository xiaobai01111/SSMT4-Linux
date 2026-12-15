//! 用正式安装宿主跑完整队列，只有强杀事务切点使用同一入口的测试进程。

use rusqlite::{auto_extension, ffi};
use std::{env, ffi::c_int, fs, path::Path, process::Command, ptr};

fn run(scenario: &str) {
    run_fixture("download.cases", &[scenario]);
}

fn run_fixture(module: &str, args: &[&str]) {
    // 同一套 HTTP、来源与真实归档也用于桌面手动验收。
    let status = Command::new("python3")
        .arg("-B")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures"))
        .arg(module)
        .args(args)
        .arg(env!("CARGO_BIN_EXE_ssmt4-linux"))
        .env("SSMT4_CHECKPOINT_EXE", env::current_exe().expect("定位事务切点测试宿主"))
        .status()
        .expect("启动真实宿主测试");
    assert!(status.success(), "{module} {args:?}: {status}");
}

#[test]
fn queue_resume_restart_and_active_cancel() {
    run("transfers");
}

// 清空跨越多个历史页；一个更早入队的暂停任务在清空之后仍能成为新的完成记录。
#[test]
fn clearing_all_history_preserves_installs_and_live_jobs() {
    run("clear_history");
}

#[test]
fn migoto_cached_packages_enter_shared_history_without_duplicate_tasks() {
    run("migoto_cached");
}

#[test]
#[ignore = "需要直连 ReShade 官方 HTTPS 下载站点"]
fn official_reshade_download_and_offline_reuse() {
    run_fixture("download.official", &[]);
}

#[test]
fn renumbered_migoto_failure_keeps_the_terminal_receipt_and_logs_once() {
    run("migoto_renumbered");
}

#[test]
fn remote_mod_socket_reconciles_only_its_own_publication() {
    run("remote_mod");
}

// 临时断网保留已确认范围，重启后必须由用户在原任务上继续。
#[test]
fn interrupted_network_pauses_until_explicit_resume() {
    run("network_pause");
}

// API 移除后保留已冻结任务、离线目录和本机安装，但不能拿旧链接发起新下载。
#[test]
fn missing_routes_preserve_frozen_components_and_reject_new_requests() {
    run("missing_routes");
}

#[test]
fn installation_control_receipt_and_failure() {
    run("installation");
}

#[test]
fn queued_paused_active_cancellation_and_history_pages() {
    run("cancellations");
}

#[test]
fn completed_archive_survives_crash_before_install() {
    run("verifying");
}

#[test]
fn interrupted_extraction_restarts_from_verified_archive() {
    run("extracting");
}

#[test]
fn signed_candidate_survives_crash_at_publication_rename() {
    run("before-rename");
}

#[test]
fn already_renamed_install_is_not_published_again() {
    run("complete");
}

// 两组公开 API 场景也由无探针宿主执行，以免测试构建绕过真实包体或所有权校验。
#[test]
fn binary_package_layouts_and_source_only_policy() {
    run("packages");
}

#[test]
fn conflicting_names_and_receipts_never_authorize_removal() {
    run("ownership");
}

#[test]
fn worker_reconciles_transient_commit_error_without_reextracting() {
    run("retry");
}

// 三个切点分别验证未登记隔离、凭隔离身份继续，以及只剩登记的情形。
#[test]
fn interrupted_uninstall_resumes_after_rename() {
    run("renamed");
}

#[test]
fn detached_partial_uninstall_rejects_replacement() {
    run("detached");
}

#[test]
fn interrupted_uninstall_finishes_after_cleanup() {
    run("cleaned");
}

#[test]
fn worker_waits_for_category_without_failing_the_queue() {
    run("contention");
}

// 暂停用例保留原缓存并比较续传区间；重建用例则由用户移开旧业务库，不走自动升级。
#[test]
fn paused_install_retains_confirmed_file_and_task_identity() {
    run("paused-recovery");
}

#[test]
fn manual_rebuild_preserves_installations_and_unknown_legacy_files() {
    run("rebuild");
}

// 持有目录 FD 期间更换名称，与启动前已经存在的目录链接走不同的安全边界。
#[test]
fn held_roots_reject_replaced_inodes_and_intermediate_symlinks() {
    run("rebound");
}

// 只拦截仍属于业务库的安装历史/删除事务；活动任务的切点均使用真实文件系统。
// 调用者用 SIGKILL 结束暂停的宿主。瞬时错误用例不发信号，留原 worker 自行重试。
unsafe extern "C" fn checkpoint(context: *mut ffi::sqlite3_context, _: c_int, _: *mut *mut ffi::sqlite3_value) {
    if let Err(error) = fs::File::create("checkpoint.reached") {
        // 回调跨越 C ABI，不可 panic；写不了握手文件必须中止事务并保留系统错误。
        eprintln!("创建安装测试屏障失败：{error}");
        unsafe { ffi::sqlite3_result_error_code(context, ffi::SQLITE_IOERR) };
        return;
    }
    if !Path::new("fail-commit").exists() {
        // SIGSTOP 不能被捕获；到达标记后父进程无须猜测事务还有多久才会提交。
        unsafe { libc::raise(libc::SIGSTOP) };
    }
    // SQLite 仅在本回调期间借出 context；即使意外继续也绝不放过事务。
    unsafe { ffi::sqlite3_result_error(context, c"安装测试屏障未被强杀".as_ptr(), -1) };
}

unsafe extern "C" fn install_probe(db: *mut ffi::sqlite3, _: *mut *mut std::ffi::c_char, _: *const ffi::sqlite3_api_routines) -> c_int {
    // SQLite 提供已打开的连接。只注册无参数函数，不打开、关闭或保留该连接。
    unsafe {
        ffi::sqlite3_create_function_v2(
            db,
            c"fixture_checkpoint".as_ptr(),
            0,
            ffi::SQLITE_UTF8 | ffi::SQLITE_INNOCUOUS,
            ptr::null_mut(),
            Some(checkpoint),
            None,
            None,
            None,
        )
    }
}

#[test]
fn at_commit() -> Result<(), Box<dyn std::error::Error>> {
    if env::var_os("SSMT4_CHECKPOINT_CHILD").is_none() {
        return Ok(());
    }
    // 专用子进程在任何连接打开前注册函数；产品宿主和其余测试均没有此入口。
    unsafe { auto_extension::register_auto_extension(install_probe)? };
    let _lease = ssmt4_linux::storage_session(false)?;
    if let Some(id) = env::var_os("SSMT4_CHECKPOINT_REMOVE") {
        // 和独立 CLI 共用卸载入口；测试探针不出现在生产命令或 IPC 协议中。
        ssmt4_linux::proton::ui_legacy_component("proton", &["remove".into(), id], std::io::sink())?;
    } else {
        ssmt4_linux::proton::download_center_host()?;
    }
    Ok(())
}
