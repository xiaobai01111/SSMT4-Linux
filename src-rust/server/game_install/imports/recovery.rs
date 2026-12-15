//! 恢复只重新登记同代外部目录；既不建立工作区，也不赋予受管安装权限。

use super::{Binding, ImportState, Spec, invalid, layout, manifest, source, store, windows, workspace};
use crate::server::{
    database::first_column,
    metadata::{self, Delta, Item, Snapshot, personal},
    task_cache,
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs::File, io, path::Path};

// 用独立的业务类型保持恢复可选；同一游戏的重新绑定不会产生另一条可信键。
pub(crate) const KIND: &str = "game_directory_imports";
const VERSION: u32 = 1;

// 入口和已有自定义主程序同事务提交，恢复库也必须一并核对这两行。
#[derive(Default)]
pub(super) struct Pending {
    change: Option<String>,
    profile: bool,
}

impl Pending {
    pub(super) fn binding(change: Option<String>) -> Self {
        Self { change, profile: false }
    }

    pub(super) fn prepare(
        (db, game): (&Connection, &str),
        (before, after): (Option<&Value>, &Value),
        profile: Option<&Value>,
    ) -> io::Result<Self> {
        let Some(old) = profile else {
            return metadata::prepare_change((KIND, game), before, Some(after)).map(Self::binding);
        };
        let binding = Delta { kind: KIND, key: game, before, after: Some(after) };
        let current = personal::profile_value(db, game)?;
        let update = Delta { kind: personal::PROFILE, key: game, before: Some(old), after: current.as_ref() };
        Ok(Self { change: metadata::prepare_batch(&[binding, update])?, profile: true })
    }

    pub(super) fn confirm(self, db: &Connection, game: &str) -> io::Result<()> {
        if self.change.is_none() {
            return Ok(());
        }
        // 只回读本次更动的个人配置，普通导入不依赖其他恢复凭据。
        let actual = read_value(db, game).map_err(metadata::unprotected)?;
        let binding = (KIND, game, actual.as_ref());
        if !self.profile {
            return metadata::finish(self.change, actual.as_ref());
        }
        let profile = personal::profile_value(db, game).map_err(metadata::unprotected)?;
        metadata::finish_batch(self.change, &[binding, (personal::PROFILE, game, profile.as_ref())])
    }
}

// 报告的理由字段传语义键；普通操作仍有稳定业务码和可读的原生文案。
pub(crate) fn reason_key(error: &io::Error) -> Option<&'static str> {
    let state = ImportState::from_code(crate::UiIssue::from_io(error)?.code)?;
    Some(state.details().2)
}

// 逻辑记录独立于 SQLite 迁移版本，按游戏稳定标识保存原代次。
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record<G, B> {
    format_version: u32,
    game_id: G,
    binding: B,
}

pub(super) mod decimal_id {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    // i64 任务号不能经过 JSON 数字和 JavaScript 的浮点精度。
    pub fn serialize<S: Serializer>(id: &i64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(id)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.starts_with('0') || !text.bytes().all(|digit| digit.is_ascii_digit()) {
            return Err(D::Error::custom("导入任务编号不是规范十进制正整数"));
        }
        let id = text.parse().map_err(D::Error::custom)?;
        Ok(id)
    }
}

fn shape(game: &str, binding: &Binding) -> io::Result<()> {
    validate_identity(binding)?;
    // 使用登记写入时相同的文件夹、渠道和入口约束。
    let spec = Spec {
        game,
        folder: &binding.folder,
        root: &binding.root,
        channel: &binding.channel,
        entry: &binding.entry,
        explicit_entry: false,
        launcher: binding.launcher.as_ref(),
        associated: binding.associated().then_some(binding.job_id),
    };
    store::validate(&spec)
}

fn validate_identity(binding: &Binding) -> io::Result<()> {
    // 不规范化恢复载荷；不同写法不能悄悄指向另一份原件。
    if binding.job_id <= 0 || !canonical_root(&binding.root) {
        return Err(invalid("外部目录登记身份无效"));
    }
    match binding.workspace_token.as_deref() {
        Some(token) if manifest::hex(token, 32) => (),
        None if binding.launcher.is_none() => (),
        _ => return Err(invalid("外部目录登记归属无效")),
    }
    validate_relative(binding)
}

fn canonical_root(path: &Path) -> bool {
    let Some(path) = path.to_str().and_then(|path| path.strip_prefix('/')) else { return false };
    !path.chars().any(char::is_control) && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
}

fn validate_relative(binding: &Binding) -> io::Result<()> {
    let Some(relative) = &binding.drive_relative else { return Ok(()) };
    manifest::validate_path(relative)?;
    // 迁移后可在当前任务里定位，但根的旧绝对路径仍须属于同一 C: 子树。
    let expected = windows::drive_path(Path::new(""), binding.job_id).join(relative);
    if !binding.associated() || !binding.root.ends_with(expected) {
        return Err(invalid("外部目录登记的 C: 相对位置无效"));
    }
    Ok(())
}

pub(super) fn value(game: &str, binding: &Binding) -> io::Result<Value> {
    shape(game, binding)?;
    Ok(serde_json::to_value(Record { format_version: VERSION, game_id: game, binding })?)
}

pub(super) fn read_value(db: &Connection, game: &str) -> io::Result<Option<Value>> {
    let stored = store::stored(db, game)?;
    stored.as_ref().map(|binding| value(game, binding)).transpose()
}

pub(crate) fn capture(_data: &Path, db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    // 外盘离线不是删除或损坏；采集只比较业务登记，物理证据在接纳和恢复时检查。
    let mut stmt = db.prepare("SELECT * FROM game_directory_imports ORDER BY game_id").map_err(io::Error::other)?;
    let mut rows = stmt.query([]).map_err(io::Error::other)?;
    while let Some(row) = rows.next().map_err(io::Error::other)? {
        let game: String = row.get("game_id").map_err(io::Error::other)?;
        capture_row(snapshot, game, row);
    }
    Ok(())
}

fn capture_row(snapshot: &mut Snapshot, game: String, row: &rusqlite::Row<'_>) {
    // 单行格式错误不妨碍采集其他游戏，也不以缺失代替读错的登记。
    let actual = store::binding_from_row(row).and_then(|binding| value(&game, &binding));
    match actual {
        Ok(value) => snapshot.items.push(Item { kind: KIND.into(), key: game, value }),
        Err(_) => snapshot.issues.push((KIND.into(), game, "外部目录登记格式或身份无效".into())),
    }
}

// 不能把可信记录改挂到计划中的另一游戏，诊断也不能回显载荷。
fn from_item(item: &Item) -> io::Result<Binding> {
    let invalid_record = || invalid("外部目录恢复记录的版本、键或内容无效");
    let record = Record::<&str, Binding>::deserialize(&item.value).map_err(|_| invalid_record())?;
    if item.kind != KIND || item.key != record.game_id || record.format_version != VERSION {
        return Err(invalid_record());
    }
    shape(record.game_id, &record.binding).map_err(|_| invalid_record())?;
    Ok(record.binding)
}

pub(crate) fn required_installation(item: &Item) -> io::Result<Option<String>> {
    let binding = from_item(item)?;
    Ok(binding.associated().then(|| format!("{}/{}", item.key, binding.job_id)))
}

// 普通重提只验证已确认的目录；恢复另外验证登记中声明的入口。
pub(super) fn verify_binding(data: &Path, game: &str, binding: &Binding) -> io::Result<File> {
    let root = binding.root_at(data);
    let directory = binding.open_root(data, &root).map_err(ImportState::error)?;
    store::check_location(data, &root, binding.drive_relative.as_deref()).map_err(|e| source::mapping_error(&e).error())?;
    // 外盘身份不授予工作区权限，令牌或受管收据须独立核验。
    match binding.workspace_token.as_deref() {
        Some(token) => workspace::verify(data, binding, token).map_err(ImportState::error)?,
        None => verify_launcher((data, &root), game, binding).map_err(|e| source::mapping_error(&e).error())?,
    }
    Ok(directory)
}

fn verify_launcher((data, root): (&Path, &Path), game: &str, binding: &Binding) -> io::Result<()> {
    // 三个冻结的登记字段和游戏键必须同时匹配，不能借用新安装的收据。
    let expected = (game, binding.job_id, binding.folder.as_str(), binding.channel.as_str());
    let receipt = binding
        .receipt
        .as_ref()
        .filter(|row| (row.game_id.as_str(), row.job_id, row.folder.as_str(), row.channel.as_str()) == expected)
        .ok_or_else(|| invalid("缺少同一游戏、任务和渠道的原受管启动器收据"))?;
    manifest::labels(&receipt.channel, &receipt.quality, &receipt.version)?;
    if !manifest::hex(&receipt.plan_sha256, 64) {
        return Err(invalid("原受管启动器收据摘要无效"));
    }
    let relative = windows::body_location(data, receipt, (root, &binding.root_id))?;
    if relative != binding.drive_relative.as_deref() {
        return Err(invalid("外部游戏目录不再对应原启动器路径"));
    }
    Ok(())
}

fn verify_restore(data: &Path, game: &str, binding: &Binding) -> io::Result<()> {
    // 已登记非空入口必须可读；只有原本省略入口的关联可以不提供游戏 EXE。
    let directory = verify_binding(data, game, binding)?;
    super::entry::stored(&directory, &binding.entry).require_ready()
}

pub(crate) fn preflight(data: &Path, item: &Item) -> io::Result<()> {
    let mut binding = from_item(item)?;
    // 预览不依赖待替换的数据库，但必须读到真实的原启动器收据。
    if binding.associated() {
        let task = workspace::task(data, binding.job_id).map_err(|e| source::directory_error(&e).error())?;
        binding.receipt = task_cache::load(&task, layout::RECEIPT.as_ref()).map_err(|e| source::mapping_error(&e).error())?;
    }
    verify_restore(data, &item.key, &binding)
}

fn task_conflict(db: &Connection, game: &str, binding: &Binding) -> io::Result<()> {
    // 独立导入不能占用其他任务编号；关联只允许沿用原安装的完成回执。
    let sql = "SELECT EXISTS(SELECT 1 FROM managed_installations WHERE install_job=?1)
        OR EXISTS(SELECT 1 FROM game_installations WHERE (job_id=?1 OR game_id=?2) AND NOT (?3 AND job_id=?1 AND game_id=?2))
        OR EXISTS(SELECT 1 FROM install_history WHERE job_id=?1 AND NOT (?3 AND kind='game' AND phase='complete' AND release_id=?2))
        OR EXISTS(SELECT 1 FROM download_tasks WHERE
            (job_id=?1 AND NOT (?3 AND kind='game' AND json_extract(record,'$.game_id') IS ?2 AND json_extract(record,'$.phase') IS 'complete'))
            OR (kind='game' AND json_extract(record,'$.game_id')=?2 AND
                coalesce(json_extract(record,'$.phase'),'') NOT IN ('complete','cancelled','failed')))
        OR EXISTS(SELECT 1 FROM remote_mod_jobs WHERE job_id=?1 OR install_task=?1 OR game=?2)
        OR EXISTS(SELECT 1 FROM game_directory_updates WHERE current=1 AND (game_id=?2 OR job_id=?1)
            AND phase IN ('checking','ready','applying','interrupted'))";
    let occupied =
        db.query_row(sql, params![binding.job_id, game, binding.associated()], first_column::<bool>).map_err(io::Error::other)?;
    if occupied {
        return Err(invalid("游戏存在未结操作或任务编号冲突，不能重新登记"));
    }
    Ok(())
}

pub(crate) fn restore(data: &Path, db: &Connection, item: &Item) -> io::Result<()> {
    // 由恢复执行器统一提交整批；回读不匹配时连同其他行一起回滚，不在受保护事务内另开保存点。
    if db.is_autocommit() {
        return Err(invalid("导入登记还原需要外层业务事务"));
    }
    let binding = from_item(item)?;
    restore_binding((data, &item.key), db, binding)
}

fn restore_binding((data, game): (&Path, &str), db: &Connection, mut binding: Binding) -> io::Result<()> {
    task_conflict(db, game, &binding)?;
    let actual = store::stored(db, game)?;
    if actual.as_ref().is_some_and(|row| row != &binding) {
        return Err(invalid("已有不同的外部目录绑定，不能覆盖"));
    }
    // 磁盘收据还须匹配目标库中的现有安装，不能靠导入恢复建立受管关系。
    binding.receipt = binding.linked_receipt(db, game)?;
    verify_restore(data, game, &binding)?;
    store::check_overlap(db, (data, game), (&binding.root_at(data), &binding.root_id))?;
    // 完全相同的行可安全续作，但同样要通过刚才的磁盘核验。
    if actual.is_some() {
        return Ok(());
    }
    binding.insert(db, game)?;
    // INSERT 之后核对 SQLite 实际值及磁盘证据；任一变化都不提交整批。
    let current = store::lookup(db, game)?.filter(|row| *row == binding).ok_or_else(|| invalid("外部目录登记回读不匹配"))?;
    verify_restore(data, game, &current)
}
