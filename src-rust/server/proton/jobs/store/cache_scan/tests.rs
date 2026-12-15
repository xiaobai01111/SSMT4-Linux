//! 通过实际工作区、已迁移数据库和冻结归档验证三个安装类别的盘点，
//! 不调用网络或运行组件。

use super::*;
use crate::server::{
    cache_management::{Release as CacheRelease, in_test_home},
    config::DATABASE_FILE,
    database::{self, Database},
    download::DownloadManager,
    filesystem::UserDirs,
    proton::{self, Kind, layout, workspace::CacheLease},
};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, io::Write, os::unix::fs::symlink};

const ID: i64 = 41;
const BODY: &[u8] = b"verified package fixture";
const ERROR: &str = "安装阶段已失败";

struct Fixture {
    base: tempfile::TempDir,
    workspace: Private,
    job: Job,
}

impl Fixture {
    fn new(kind: Kind, phase: &str) -> io::Result<Self> {
        let base = tempfile::tempdir()?;
        let data = File::open(base.path())?;
        // 不借用测试进程的 HOME，避免并行测试指向真实组件库。
        let (workspace, job) = recorded_at((&data, base.path()), kind, phase)?;
        Ok(Self { base, workspace, job })
    }

    fn stage(&self) -> io::Result<PathBuf> {
        record_archive(&self.workspace)
    }

    fn database(&self, recorded: bool) -> io::Result<Connection> {
        // 测试写入结算后另开只读连接，扫描代码与真实宿主使用同样的权限。
        let path = self.base.path().join("config.sqlite3");
        let mut database = Database::open_at(&path).map_err(io::Error::other)?;
        if recorded {
            // 直接经过正式历史写入，
            // 保留真实冻结显示名、附件长度及停止原因。
            history::insert(database.connection().map_err(io::Error::other)?, &self.job, ("failed", Some(ERROR)))
                .map_err(io::Error::other)?;
        }
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(io::Error::other)
    }

    fn scan(&self, recorded: bool) -> io::Result<Inventory> {
        let mut out = Inventory::with_database(self.database(recorded)?);
        cache_scan(&self.base.path().join("cache"), ID, &mut out)?;
        Ok(out)
    }
}

fn recorded_at((data, base): (&File, &Path), kind: Kind, phase: &str) -> io::Result<(Private, Job)> {
    let cache = task_cache::child(data, "cache".as_ref())?;
    let directory = task_cache::child(&cache, ID.to_string().as_ref())?;
    // 冻结记录保存在其真正管理的任务目录，之后由原类别锁保护。
    let (path, job) = (base.join("cache").join(ID.to_string()), frozen_job(kind, phase)?);
    task_cache::save(&directory, "job.json".as_ref(), &job)?;
    Ok((Private { kind, directory, path }, job))
}

fn record_archive(workspace: &Private) -> io::Result<PathBuf> {
    let mut archive = File::create_new(workspace.path.join("archive"))?;
    archive.write_all(BODY)?;
    // 使用与解包器相同的创建入口，
    // 真实记录原归档、工作区和暂存树的 inode。
    let staged = stage::Stage::begin(workspace, &archive)?;
    Ok(workspace.path.join(workspace.kind.label()).join(staged.name))
}

fn frozen_job(kind: Kind, phase: &str) -> io::Result<Job> {
    // 固定摘要可以区分原归档与同名替代；三种类别只改变业务标识。
    let checksum: String = Sha256::digest(BODY).iter().map(|byte| format!("{byte:02x}")).collect();
    let release_id = format!("{}.fixture", kind.id());
    let object = json!({"id":ID,"kind":kind,"phase":phase,"release_id":release_id,"work_name":ID.to_string(),
        "error":(phase == "failed").then_some(ERROR),
        "release":{"id":release_id,"size":BODY.len(),"url":"https://example.test/archive","checksum":checksum,
            "version":"1","arch":"x86_64","source":"fixture"}});
    serde_json::from_value(object).map_err(io::Error::from)
}

fn usage(out: &Inventory, name: &str) -> Option<Usage> {
    out.entries.iter().find(|item| item.path.ends_with(name)).map(|item| item.claim.usage)
}

#[test]
fn settled_archives_have_proof_but_incidental_files_and_imports_do_not() -> io::Result<()> {
    // 三种安装类型必须认领各自路径，
    // 不能只有 Proton 识别阶段凭据。
    for kind in [
        Kind::resolve("proton").expect("测试组件声明"),
        Kind::resolve("dxvk").expect("测试组件声明"),
        Kind::resolve("vkd3d").expect("测试组件声明"),
    ] {
        let fixture = Fixture::new(kind, "failed")?;
        let tree = fixture.stage()?;
        let external = fixture.base.path().join("imported.dll");
        let write_import = fs::write(&external, b"user content");
        write_import?;
        // 源树内允许量度链接自身，但不能从链接进入外部用户导入的版本。
        let link = symlink(&external, tree.join("external"));
        link?;
        let out = fixture.scan(true)?;
        // 候选目录证明不延伸到未签名的叶子，
        // 原归档却有独立可确认的证据。
        assert!(matches!(usage(&out, "archive"), Some(Usage::Released(Some(_)))));
        assert_eq!(usage(&out, "stage.json"), Some(Usage::InUse));
        assert_eq!(usage(&out, "external"), Some(Usage::Unknown));
        assert!(out.entries.iter().all(|item| item.claim.owner.task == Some(ID) && item.path != external));
        let imported = fs::read(external)?;
        assert_eq!(imported, b"user content");
    }
    Ok(())
}

#[test]
fn unfinished_publish_and_a_replaced_archive_remain_protected() -> io::Result<()> {
    let fixture = Fixture::new(Kind::resolve("dxvk").expect("测试组件声明"), "publishing")?;
    let tree = fixture.stage()?;
    let write_candidate = fs::write(tree.join("unpacked.dll"), b"future final body");
    write_candidate?;
    let before = fixture.scan(false)?;
    // 盘上进入发布并不等于已经完成业务结算。
    assert_eq!(usage(&before, "archive"), Some(Usage::RecoveryRequired));
    assert_eq!(usage(&before, "unpacked.dll"), Some(Usage::RecoveryRequired));
    // 原归档仍用另一文件名占据同一 inode；
    // 同内容的替代物不能充当已验证附件。
    let archive = fixture.workspace.path.join("archive");
    let detach = fs::rename(&archive, archive.with_file_name("original"));
    detach?;
    let replace = fs::write(&archive, BODY);
    replace?;
    assert_eq!(usage(&fixture.scan(false)?, "archive"), Some(Usage::Unknown));
    Ok(())
}

#[test]
fn root_level_legacy_migration_is_owned_but_kept_for_its_business_recovery() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = File::open(temp.path())?;
    // 根级操作文件绑定自己的缓存卷，与任何数字工作目录无关。
    let cached = json!({"kind":"proton","cache":layout::identity(&root)?,"row":{
        "id":"proton.fixture","family_name":"fixture","version":"1","family_id":null,
        "arch":null,"family_dir":"fixture","version_dir":"1","install_job":null,"package_type":"binary",
        "receipt_defaults":0,"state":"migrating","remove_token":null,"detached":false,
        "object_id":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1],"staging_id":null}});
    task_cache::save(&root, "proton-installation.json".as_ref(), &cached)?;
    let mut out = Inventory::default();
    proton::cache_scan_root(temp.path(), &mut out)?;
    // 老版迁入没有任务号，仍是类别业务日志，
    // 留给专用恢复，不混进可删归档。
    assert_eq!(usage(&out, "proton-installation.json"), Some(Usage::RecoveryRequired));
    assert!(out.issues.is_empty());
    Ok(())
}

#[test]
fn cleanup_uses_both_component_locks_and_keeps_the_verified_archive_role() -> io::Result<()> {
    in_test_home(
        "server::proton::jobs::store::cache_scan::tests::cleanup_uses_both_component_locks_and_keeps_the_verified_archive_role",
        release_in_user,
    )
}

fn release_in_user() -> io::Result<()> {
    let dirs = UserDirs::current()?;
    let data = dirs.open_data_dir()?;
    let kind = Kind::resolve("dxvk").expect("测试组件声明");
    task_cache::child(&data, kind.label().as_ref())?;
    let (workspace, job) = recorded_at((&data, &dirs.data_dir()), kind, "failed")?;
    record_archive(&workspace)?;
    let mut database = database::for_user()?;
    history::insert(database.connection().map_err(io::Error::other)?, &job, ("failed", Some(ERROR))).map_err(io::Error::other)?;
    let conn =
        Connection::open_with_flags(dirs.config_dir().join(DATABASE_FILE), OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(io::Error::other)?;
    let cache = dirs.data_dir().join("cache");
    let mut found = Inventory::with_database(conn);
    cache_scan(&cache, ID, &mut found)?;
    let archive = found.entries.iter().find(|item| item.path.ends_with("archive")).expect("有已核验归档");
    let request = CacheRelease::for_test(&cache, archive, true)?;
    let manager = DownloadManager::new().map_err(io::Error::other)?;
    assert_busy((&cache, &manager), &workspace, &request)?;
    assert!(proton::cache_release(&manager, &cache, &request)?);
    assert!(!proton::cache_release(&manager, &cache, &request)?);
    // 安装和清理历史仍可复核，选中的文件不带走配套工作区和凭据。
    assert!(workspace.path.join("job.json").is_file());
    assert!(workspace.path.join(stage::JOURNAL).is_file());
    Ok(())
}

fn assert_busy((root, manager): (&Path, &DownloadManager), workspace: &Private, request: &CacheRelease<'_>) -> io::Result<()> {
    // 类别锁可由独立组件命令持有，
    // 目录锁也可由宿主的终态回放单独持有。
    let lease = CacheLease::acquire(root, workspace.kind)?;
    let blocked = proton::cache_release(manager, root, request).expect_err("类别操作仍持锁");
    assert_eq!(blocked.kind(), io::ErrorKind::WouldBlock);
    drop(lease);
    workspace.directory.try_lock().map_err(io::Error::from)?;
    let report = proton::cache_release(manager, root, request).expect_err("回放仍持任务锁");
    workspace.directory.unlock()?;
    assert_eq!(report.kind(), io::ErrorKind::WouldBlock);
    assert!(request.expected.path.is_file());
    Ok(())
}
