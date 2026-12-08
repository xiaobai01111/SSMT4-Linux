//! 临时 HOME、正式迁移后的 SQLite，与宿主相同的卸载状态机。

// 每个需要恢复库的测试在独立子进程中运行，不改测试进程的 HOME。
macro_rules! isolated {
    ($name:ident) => {
        let Some(_session) = isolated(concat!(module_path!(), "::", stringify!($name)))? else {
            return Ok(());
        };
    };
}

mod binding;
mod recovery;
use super::*;
use crate::server::{
    config::DATABASE_FILE,
    game_install::{
        installed_metadata::recovery as install_recovery,
        layout::{PREFIX, RECEIPT},
        manifest::Plan,
    },
};
use rusqlite::params;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;

struct Fixture {
    tmp: TempDir,
    db: Database,
    row: Installed,
}

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

fn isolated(test: &str) -> Result<Option<metadata::Session>> {
    const TEST_HOME: &str = "SSMT4_TEST_UNINSTALL_HOME";
    if let Some(home) = env::var_os(TEST_HOME) {
        assert_eq!(env::var_os("HOME"), Some(home));
        let session = metadata::Session::start()?;
        assert!(metadata::initialized()?, "{}", session.reason());
        // 会话在用例期间持有布局租约，模拟宿主运行卸载时的条件。
        return Ok(Some(session));
    }
    let home = tempfile::tempdir()?;
    let (_, test) = test.split_once("::").expect("测试路径含 crate 名");
    let output = Command::new(env::current_exe()?)
        .args(["--exact", test])
        .env("HOME", home.path())
        .env(TEST_HOME, home.path())
        // 开发桌面环境不能把固定恢复库重定向到项目工作树。
        // 单独清理项目资源路径，夹具即使从开发宿主启动也只读取测试安装。
        .env_remove(crate::RESOURCE_ENV)
        .env_remove("SSMT4_DESKTOP_PORT")
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    // libtest 在筛选不到用例时也正常退出；须确认子进程实际运行了用例。
    assert!(output.status.success() && stdout.contains("running 1 test\n"), "{stdout}{}", String::from_utf8_lossy(&output.stderr),);
    Ok(None)
}

fn frozen(row: &Installed) -> Result<Vec<u8>> {
    // 原计划引用入口；当前本体故意没有该文件，避免用验证入口代替卸载授权。
    let plan = json!({
        "gameId": row.game_id, "folder": row.folder, "entry": row.entry,
        "channel": row.channel, "quality": row.quality, "version": row.version,
        "revision": "b".repeat(64), "targetSha256": "c".repeat(64),
        "assets": [{"path": row.entry, "urls": ["https://example.test/entry"], "size": 1,
                    "hash": {"sha256": "d".repeat(64)}}],
        "install": {"kind": "files"}, "totalSize": 1
    });
    Ok(serde_json::to_vec(&plan)?)
}

// 文件断言附带真实夹具位置，失败时可区分原本体、隔离名和替代目录。
fn expect_file(path: PathBuf, expected: &[u8]) -> Result<()> {
    let actual = fs::read(&path)?;
    assert_eq!(actual, expected, "{}", path.display());
    Ok(())
}

fn sample(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let written = fs::write(path, bytes);
    written.map_err(|e| io::Error::new(e.kind(), format!("创建夹具 {}：{e}", path.display())))
}

// 夹具移动自身模拟用户操作，不使用生产的隔离和归属助手。
fn relocate(source: &Path, target: &Path) -> io::Result<()> {
    let moved = fs::rename(source, target);
    moved.map_err(|e| io::Error::new(e.kind(), format!("移动夹具 {} 至 {}：{e}", source.display(), target.display())))
}

impl Fixture {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let mut db = Database::open_at(&tmp.path().join(DATABASE_FILE))?;
        let mut row = Installed {
            job_id: 9,
            game_id: "fixture".into(),
            folder: "游戏".into(),
            channel: String::new(),
            quality: String::new(),
            version: "1".into(),
            entry: "missing.exe".into(),
            plan_sha256: String::new(),
        };
        let plan = frozen(&row)?;
        // 登记和收据必须指向下方内联保存的同一串计划字节。
        row.plan_sha256 = crate::checksum::hex(Sha256::digest(&plan));
        let installed = db.connection()?.execute(
            "INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![row.game_id, row.job_id, row.folder, row.channel, row.quality, row.version, row.entry, row.plan_sha256],
        )?;
        let history = db.connection()?.execute(
            "INSERT INTO install_history(job_id,kind,release_id,phase,display_name) VALUES(9,'game','fixture','complete','游戏')",
            [],
        )?;
        assert_eq!((installed, history), (1, 1));
        let mut me = Self { tmp, db, row };
        me.seed()?;
        // 本体证明取自实际目录，而不是从原计划或收据内容推导。
        let site = Site::locate(me.tmp.path(), &me.row)?;
        let proof = body_id(&site.root, &site.source()?)?.ok_or_else(conflict)?;
        let conn = me.db.connection()?;
        let signed = conn.execute("UPDATE game_installations SET body_id=?1", [proof])?;
        // 直装只需保存原计划，不为夹具捏造完整性索引。
        let originals = conn.execute(
            "INSERT INTO game_installed_metadata(job_id,plan_sha256,plan_bytes) VALUES(?1,?2,?3)",
            params![me.row.job_id, me.row.plan_sha256, plan],
        )?;
        assert_eq!((signed, originals), (1, 1));
        Ok(me)
    }

    fn root(&self) -> PathBuf {
        self.tmp.path().join("Game/9")
    }
    fn body(&self) -> PathBuf {
        self.root().join(&self.row.folder)
    }

    fn seed(&self) -> Result<()> {
        // 正式树、独立容器、旧缓存、其他安装和外部安装各自带有可对照的哨兵。
        for name in ["Game/9/游戏/save", "Game/9/Prefix", "Game/10/其他游戏", "cache/9", "外部游戏"] {
            let path = self.tmp.path().join(name);
            fs::create_dir_all(&path)?;
            sample(&path.join("keep"), b"original")?;
        }
        // 私有目录不依赖运行者的 umask；安全边界与生产目录相同。
        for name in ["Game", "Game/9", "Game/9/游戏", "Game/9/Prefix"] {
            fs::set_permissions(self.tmp.path().join(name), fs::Permissions::from_mode(0o700))?;
        }
        let path = self.root().join(RECEIPT);
        sample(&path, &serde_json::to_vec(&self.row)?)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        sample(&self.root().join("container.log"), b"log")?;
        Ok(())
    }

    fn uninstall(&mut self) -> io::Result<()> {
        let data = self.tmp.path();
        let root = File::open(data)?;
        run(&self.row, (data, root), &mut self.db)
    }

    fn key(&self) -> String {
        install_recovery::key(&self.row.game_id, self.row.job_id)
    }

    // 准备与确认分开，才能复现安装已登记而回执仍待确认的窗口。
    fn stage_archive(&self) -> Result<(String, Value)> {
        let db = self.db.read_connection()?;
        let raw: Vec<u8> = db.query_row(
            "SELECT plan_bytes FROM game_installed_metadata WHERE job_id=?1",
            [self.row.job_id],
            crate::server::database::first_column,
        )?;
        let plan = Plan::read_verified(raw.as_slice(), &self.row.plan_sha256)?;
        // 通过正式归档入口保存摘要对象，不在夹具里直接写入可信头。
        let item = install_recovery::candidate(self.tmp.path(), db, (&plan, self.row.job_id))?;
        let change = metadata::prepare_change((&item.kind, &item.key), None, Some(&item.value))?;
        Ok((change.expect("首次归档应准备凭据"), item.value))
    }

    fn archive(&self) -> Result<()> {
        let (change, value) = self.stage_archive()?;
        metadata::finish(Some(change), Some(&value))?;
        Ok(())
    }

    fn remaining(&mut self) -> Result<(i64, i64, i64)> {
        // 独立查三个计数，不能把仍有登记但历史丢失的状态误判成成功。
        let sql = "SELECT (SELECT count(*) FROM game_installations),(SELECT count(*) FROM game_removals),
            (SELECT count(*) FROM install_history WHERE job_id=9 AND kind='game' AND phase='complete')";
        Ok(self.db.connection()?.query_row(sql, [], |r| r.try_into())?)
    }

    // 不复用数据库连接或旧目录 FD，
    // 让重试完全依赖同步落盘的凭据。
    fn restart(self) -> Result<Self> {
        let Self { tmp, db, row } = self;
        db.shutdown()?;
        let db = Database::open_at(&tmp.path().join(DATABASE_FILE))?;
        Ok(Self { tmp, db, row })
    }
}

#[test]
fn corrupt_install_removes_only_the_body() -> Result<()> {
    isolated!(corrupt_install_removes_only_the_body);
    let mut f = Fixture::new()?;
    f.archive()?;
    symlink(f.tmp.path().join("外部游戏"), f.body().join("alias"))?;
    fs::hard_link(f.root().join(PREFIX).join("keep"), f.body().join("hard"))?;
    f.uninstall()?;
    assert!(!f.body().try_exists()?);
    assert_eq!(f.remaining()?, (0, 0, 1));
    // 正文内部的存档随本体移除，而其中指向容器或外部安装的链接不能影响目标。
    for name in ["Game/9/Prefix", "cache/9", "Game/10/其他游戏", "外部游戏"] {
        expect_file(f.tmp.path().join(name).join("keep"), b"original")?;
    }
    expect_file(f.root().join("container.log"), b"log")?;
    expect_file(f.root().join(RECEIPT), &serde_json::to_vec(&f.row)?)?;
    Ok(())
}

#[test]
fn stale_id_or_changed_receipt_cannot_authorize_deletion() -> Result<()> {
    isolated!(stale_id_or_changed_receipt_cannot_authorize_deletion);
    let mut f = Fixture::new()?;
    // 同一游戏但任务号过期，即使游戏仍登记也没有权限改动数据。
    f.row.job_id += 1;
    assert!(f.uninstall().is_err());
    f.row.job_id -= 1;
    // 同样的 JSON 字段也不能替换已发布的精确收据字节。
    sample(&f.root().join(RECEIPT), &serde_json::to_vec_pretty(&f.row)?)?;
    assert!(f.uninstall().is_err());
    assert!(f.body().join("save/keep").is_file());
    assert_eq!(f.remaining()?, (1, 0, 1));
    Ok(())
}

#[test]
fn missing_or_redirected_body_never_releases_registration() -> Result<()> {
    isolated!(missing_or_redirected_body_never_releases_registration);
    let mut f = Fixture::new()?;
    let original = f.tmp.path().join("original");
    relocate(&f.body(), &original)?;
    assert!(f.uninstall().is_err());
    symlink(&original, f.body())?;
    assert!(f.uninstall().is_err());
    // 链接移走后换成普通目录；
    // 即使父收据正确，新目录也不能继承原本体的授权。
    fs::remove_file(f.body())?;
    fs::create_dir(f.body())?;
    sample(&f.body().join("keep"), b"external game")?;
    assert!(f.uninstall().is_err());
    expect_file(f.body().join("keep"), b"external game")?;
    expect_file(original.join("save/keep"), b"original")?;
    assert_eq!(f.remaining()?, (1, 0, 1));
    Ok(())
}
