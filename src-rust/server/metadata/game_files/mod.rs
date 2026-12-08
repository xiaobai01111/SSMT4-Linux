//! 游戏设置恢复只接受已登记交付声明，并且只写入原任务仍持有的本体或 C:。
mod binding;
mod disk;

use super::{Item, Snapshot, invalid, open_blob, sql};
use crate::server::{
    game_install::registry::{self, Installed},
    resource_updater::game::{InstallSource, RecoveryFile, RecoveryScope},
};
use binding::{Registry, database, scoped};
use disk::Target;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{fs::File, io, path::Path};

pub(super) const KIND: &str = "game-config-file";

// 正文由现有对象库按摘要定位；路径和身份只取自身声明与收据。
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Blob {
    object_sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Candidate {
    format_version: u32,
    // 同一游戏重装后，旧档保留在原任务键下，不能由新收据认领。
    game_id: String,
    task_id: String,
    declaration: RecoveryFile,
    // 格式和摘要只能从有效的归档对象解析，不能作为渲染进程提供的路径。
    contents: Blob,
}

impl Candidate {
    fn check(&self, row: &Installed, expected_key: &str) -> io::Result<()> {
        let matches = self.format_version == 1 && self.task_id == row.job_id.to_string() && expected_key == key(row, &self.declaration);
        matches.then_some(()).ok_or_else(|| invalid("设置副本不属于当前游戏和安装任务"))
    }

    fn bytes(&self) -> io::Result<Vec<u8>> {
        // 读取档案后再次检查这次用于发布的字节，而非只信任打开时的原件摘要。
        let bytes = disk::settings(open_blob(&self.contents.object_sha256)?, &self.declaration)?;
        if super::objects::digest(&bytes) != self.contents.object_sha256 {
            return Err(invalid("游戏设置原件与可信摘要不符"));
        }
        Ok(bytes)
    }
}
// 作用域和原路径用于展示与区分多个文件，不由界面的选择请求反向构造。
fn key(row: &Installed, file: &RecoveryFile) -> String {
    format!("{}/{}/{}/{}", row.game_id, row.job_id, file.scope.name(), file.path)
}

fn note(snapshot: &mut Snapshot, key: String, error: &io::Error) {
    // 文件叶子 ENOENT 会单独成为可恢复缺失；这里的 ENOENT 指安装或资源离线。
    if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::WouldBlock) {
        snapshot.deferred.insert((KIND.into(), key.clone()));
    }
    snapshot.issues.push((KIND.into(), key, error.to_string()));
}

// 保留同一份已打开原件；播种或接受时逐字节核对，扫描本身不写 Metadata。
fn scan_file(snapshot: &mut Snapshot, (row, file): (&Installed, &RecoveryFile), root: &File) -> io::Result<()> {
    let target = Target::locate(root, &file.path)?;
    let current = target.current(file)?;
    let key = key(row, file);
    let witness = target.witness(current.as_ref())?;
    snapshot.witnesses.insert((KIND.into(), key.clone()), witness);
    // 叶子缺失也记录父目录见证，离线或检查失败则不会写入这个见证。
    let Some(current) = current else { return Ok(()) };
    let candidate = Candidate {
        format_version: 1,
        game_id: row.game_id.clone(),
        task_id: row.job_id.to_string(),
        declaration: file.clone(),
        contents: Blob { object_sha256: current.digest.clone() },
    };
    snapshot.blobs.entry(current.digest).or_insert(current.file);
    let value = serde_json::to_value(candidate)?;
    snapshot.items.push(Item { kind: KIND.into(), key, value });
    Ok(())
}

struct Inspection<'a> {
    row: &'a Installed,
    snapshot: &'a mut Snapshot,
}

impl Inspection<'_> {
    fn file(&mut self, file: &RecoveryFile, root: Result<&File, &io::Error>) {
        let root = match root {
            Ok(root) => root,
            Err(error) => {
                note(self.snapshot, key(self.row, file), error);
                return;
            }
        };
        if let Err(error) = scan_file(self.snapshot, (self.row, file), root) {
            note(self.snapshot, key(self.row, file), &error);
        }
    }

    fn scope(&mut self, (source, scope): (&InstallSource, RecoveryScope), task: &File) {
        let mut files = source.recovery_files().iter().filter(|f| f.scope == scope).peekable();
        if files.peek().is_none() {
            return;
        }
        // 同一作用域共用固定的根和锁；文件读错只影响该声明，不淘汰同一游戏其他键。
        let root = scoped((task, self.row), scope, true);
        for file in files {
            self.file(file, root.as_ref());
        }
    }

    fn game(&mut self, registry: Registry<'_>, source: &InstallSource) {
        // 证据和锁都通过后才能扫文件；缺少任一项时仍给每个已知声明保留诊断。
        let task = registry.task(self.row).and_then(|task| Ok((task, registry.observe_lock(&self.row.game_id)?)));
        match task {
            Ok((task, _lease)) => {
                for scope in [RecoveryScope::Game, RecoveryScope::Prefix] {
                    self.scope((source, scope), &task);
                }
            }
            Err(error) => {
                for file in source.recovery_files() {
                    note(self.snapshot, key(self.row, file), &error);
                }
            }
        }
    }
}

fn read_games(data: &Path, db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    let registry = Registry(data, db);
    let mut stmt = db.prepare("SELECT game_id,job_id FROM game_installations ORDER BY game_id").map_err(sql)?;
    let games = stmt.query_map([], |r| r.try_into()).map_err(sql)?;
    for pair in games {
        let (game, job): (String, i64) = pair.map_err(sql)?;
        inspect_game(registry, (&game, job), snapshot);
    }
    Ok(())
}

// 资源声明不可读时没有可靠的路径列表，只能用任务作用域约束既有可信键。
fn inspect_game(registry: Registry<'_>, (game, job): (&str, i64), snapshot: &mut Snapshot) {
    let installed = registry::lookup(registry.1, game).and_then(|row| row.ok_or_else(|| invalid("游戏登记不可核验")));
    match installed.and_then(|row| Ok((registry.declared(&row)?, row))) {
        Ok((Some(source), row)) => Inspection { row: &row, snapshot }.game(registry, &source),
        Ok((None, _)) => (),
        Err(error) => note(snapshot, format!("{game}/{job}/*"), &error),
    }
}

// 盘点失败不传播成主库损坏。没有声明的健康游戏不产生设置项。
pub(super) fn capture(data: &Path, db: &Connection, snapshot: &mut Snapshot) {
    if let Err(error) = read_games(data, db, snapshot) {
        note(snapshot, "*".into(), &error);
    }
}

// 预检和写入重新查询完全相同的登记与声明；归档不能提名新路径。
struct Site {
    // 资源租约与游戏会话锁保持到同卷发布完成，不能只在预览拿一次锁。
    record: Installed,
    _source: InstallSource,
    _game_lease: Option<File>,
    root: File,
}

impl Site {
    fn locate((data, config): (&Path, &Path), (key, value): (&str, &Candidate), apply: bool) -> io::Result<Self> {
        // 执行时先拿游戏锁再从库中读取登记，防止锁等待期间复用失效的收据。
        let db = database(config)?;
        let registry = Registry(data, &db);
        let lease = apply.then(|| registry.game_lock(&value.game_id)).transpose()?;
        let record = registry::lookup(&db, &value.game_id)?.ok_or_else(|| invalid("游戏安装未登记，设置仍待还原"))?;
        value.check(&record, key)?;
        let source = registry
            .declared(&record)?
            .filter(|source| source.recovery_files().contains(&value.declaration))
            .ok_or_else(|| invalid("当前已校验资源未声明该游戏设置"))?;
        let root = scoped((&registry.task(&record)?, &record), value.declaration.scope, apply)?;
        Ok(Self { record, _source: source, _game_lease: lease, root })
    }

    fn reopen(&self, registry: Registry<'_>, file: &RecoveryFile) -> io::Result<File> {
        // 对照活动路径重新固定根；Prefix 的锁仍由原打开描述符持有。
        let task = registry.task(&self.record)?;
        scoped((&task, &self.record), file.scope, false)
    }
}

pub(super) fn preflight(roots: (&Path, &Path), item: &Item) -> io::Result<()> {
    check_target(roots, item, false)
}

pub(super) fn preflight_write(roots: (&Path, &Path), item: &Item) -> io::Result<()> {
    check_target(roots, item, true)
}

fn check_target(roots: (&Path, &Path), item: &Item, write: bool) -> io::Result<()> {
    // 只读预检不创建锁文件或缺失的目标父目录。
    let value: Candidate = serde_json::from_value(item.value.clone())?;
    let site = Site::locate(roots, (&item.key, &value), false)?;
    let target = Target::locate(&site.root, &value.declaration.path)?;
    target.current(&value.declaration)?;
    if write {
        target.check_writable()?;
    }
    Ok(())
}

pub(super) fn restore(roots: (&Path, &Path), item: &Item, witness: Option<&str>) -> io::Result<()> {
    // 还原候选含字节原件，不接受仅有文件名或摘要的恢复请求。
    let value: Candidate = serde_json::from_value(item.value.clone())?;
    let file = &value.declaration;
    let bytes = value.bytes()?;
    let site = Site::locate(roots, (&item.key, &value), true)?;
    let target = Target::locate(&site.root, &file.path)?;
    // 预览到发布之间即使仅替换了文件 inode，也必须重新确认原件。
    let current = target.current(file)?;
    if Some(target.witness(current.as_ref())?.as_str()) != witness {
        return Err(invalid("现场设置或目录已改变，请重新校验并选择"));
    }
    let db = database(roots.1)?;
    target.publish((file, &bytes), current.as_ref(), || site.reopen(Registry(roots.0, &db), file))
}
