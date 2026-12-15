//! 只投影最近一次检查的类别和状态；导出同一正文，从不采集现场或重新执行检查。
mod window;
use super::{
    DIAGNOSTIC_EXPORT_INPUT_LIMIT, browser, business_db, configuration, directory_imports, fixed::Store, game_files, installs, invalid,
    personal, resources, sql,
};
use crate::server::filesystem::{open_existing, published_unsynced, write_new_at};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};
use uuid::{Uuid, Variant};
pub(super) use window::{window_preview, window_save};

// 回执、公开正文和宿主请求分别设限；导出还需要目录身份等额外字段。
const CACHE_LIMIT: usize = 4 * 1024 * 1024;
const TEXT_LIMIT: usize = 64 * 1024;
const SCHEMA_VERSION: u8 = 1;

// 预览与导出共用此封闭格式，不能在正文中夹带未识别字段。
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DiagnosticReport {
    schema_version: u8,
    receipt: ReceiptSummary,
}

// 缺库、无回执和读错均不代表本次检查全部通过。
#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "camelCase", deny_unknown_fields)]
enum ReceiptSummary {
    Saved { mode: Mode, counts: Vec<Count> },
    MissingStore {},
    NoReceipt {},
    Unavailable {},
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Mode {
    Normal,
    Recovery,
}

// 只按类别和状态统计，正文不保留单条记录的名称或顺序。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Count {
    category: Category,
    state: State,
    count: u32,
}

impl Count {
    fn bucket(&self) -> (Category, State) {
        (self.category, self.state)
    }
}

// 枚举顺序决定规范正文中的统计顺序，不能由现场的遍历顺序决定。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Category {
    Browser,
    Configuration,
    Database,
    GameFiles,
    Installations,
    Layout,
    Metadata,
    PersonalData,
    RecoveryPlan,
    Resources,
    Runtime,
    Unknown,
}

impl Category {
    fn of(kind: &str) -> Self {
        const FIXED: &[(&str, Category)] = &[
            ("browser", Category::Browser),
            (business_db::KIND, Category::Database),
            (game_files::KIND, Category::GameFiles),
            ("layout", Category::Layout),
            ("metadata", Category::Metadata),
            ("recovery-plan", Category::RecoveryPlan),
            ("bootstrap", Category::Runtime),
            ("runtime", Category::Runtime),
            ("session", Category::Runtime),
        ];
        // 固定域优先，适配器扩展的对象归类仍以各自的类型定义为准。
        FIXED.iter().find_map(|&(name, category)| (name == kind).then_some(category)).unwrap_or_else(|| Self::of_item(kind))
    }

    fn of_item(kind: &str) -> Self {
        match kind {
            kind if browser::is_kind(kind) => Self::Browser,
            kind if configuration::is_kind(kind) => Self::Configuration,
            kind if installs::is_kind(kind) || kind == directory_imports::KIND => Self::Installations,
            kind if personal::is_kind(kind) => Self::PersonalData,
            kind if kind == resources::ROOT_SCOPE.0 || resources::is_kind(kind) => Self::Resources,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum State {
    Added,
    Changed,
    Consistent,
    Corrupted,
    Excluded,
    Missing,
    RuntimePending,
    Unavailable,
    Unknown,
}

impl State {
    fn of(value: &str) -> Self {
        // 新版内部状态可归到未知桶，但导出格式仍只允许枚举中的公开值。
        const STATES: &[(&str, State)] = &[
            ("added", State::Added),
            ("changed", State::Changed),
            ("consistent", State::Consistent),
            ("corrupted", State::Corrupted),
            ("excluded", State::Excluded),
            ("missing", State::Missing),
            ("runtime-pending", State::RuntimePending),
            ("unavailable", State::Unavailable),
        ];
        STATES.iter().find_map(|&(name, state)| (name == value).then_some(state)).unwrap_or(Self::Unknown)
    }
}

// 缓存来自旧回执，也可能有与摘要无关的字段；只反序列化所需投影。
#[derive(Deserialize)]
struct CachedReceipt<'a> {
    mode: Mode,
    #[serde(borrow)]
    items: Vec<CachedItem<'a>>,
}

#[derive(Deserialize)]
struct CachedItem<'a> {
    #[serde(borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    state: Cow<'a, str>,
}

fn read_cached(db: &Connection) -> io::Result<Option<Vec<u8>>> {
    // 同一读事务固定 rowid。增量句柄先核对长度，不让 SQLite 把整条不可信正文交给解析器。
    let tx = db.unchecked_transaction().map_err(sql)?;
    let row = tx.query_row("SELECT rowid,typeof(value) FROM state WHERE name='report'", [], |r| r.try_into());
    // 未写过报告与已存在但无法解释的报告走不同的公开状态。
    let Some((id, kind)): Option<(i64, String)> = row.optional().map_err(sql)? else { return Ok(None) };
    if kind != "text" {
        return Err(invalid("检查回执无效"));
    }
    let mut blob = tx.blob_open("main", "state", "value", id, true).map_err(sql)?;
    let size = blob.len();
    if size > CACHE_LIMIT {
        return Err(invalid("检查回执过长"));
    }
    let mut bytes = vec![0; size];
    blob.read_exact(&mut bytes)?;
    // 结束增量读取后才提交，避免跨越 SQLite 句柄的事务边界。
    drop(blob);
    let committed = tx.commit().map(|()| bytes).map_err(sql)?;
    Ok(Some(committed))
}

fn latest(db: &Connection) -> io::Result<ReceiptSummary> {
    let Some(bytes) = read_cached(db)? else { return Ok(ReceiptSummary::NoReceipt {}) };
    // 其他字段直接跳过，不保留路径、业务键、指纹、会话信息或错误原文。
    let cached: CachedReceipt<'_> = serde_json::from_slice(&bytes)?;
    let mut buckets = BTreeMap::new();
    // 连凭据是否存在都不对外披露；它不是可分享的诊断统计。
    for item in cached.items.into_iter().filter(|item| item.kind != "credential") {
        *buckets.entry((Category::of(&item.kind), State::of(&item.state))).or_insert(0) += 1;
    }
    let counts = buckets.into_iter().map(|((category, state), count)| Count { category, state, count }).collect();
    Ok(ReceiptSummary::Saved { mode: cached.mode, counts })
}

// 尾换行也是规范正文的一部分，验证通过后按原字节导出。
fn report_text(report: &DiagnosticReport) -> serde_json::Result<String> {
    let mut text = serde_json::to_string_pretty(report)?;
    text.push('\n');
    Ok(text)
}

// 公开状态不返回本地错误原文，也不因读取缓存失败而触发扫描。
fn current() -> io::Result<(DiagnosticReport, String)> {
    let receipt = match Store::existing_cached() {
        Ok(Some(store)) => latest(&store.db).unwrap_or(ReceiptSummary::Unavailable {}),
        Ok(None) => ReceiptSummary::MissingStore {},
        Err(_) => ReceiptSummary::Unavailable {},
    };
    let report = DiagnosticReport { schema_version: SCHEMA_VERSION, receipt };
    let text = report_text(&report)?;
    if text.len() > TEXT_LIMIT {
        return Err(invalid("诊断摘要过长"));
    }
    Ok((report, text))
}

// 保持既有命令行协议，窗口预览另带本次选择的编号。
pub(super) fn preview() -> io::Result<Value> {
    let (_, text) = current()?;
    Ok(json!({ "text": text }))
}

// 设备和 inode 保持十进制字符串，避免宿主 JSON 的整数精度损失。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportRequest {
    directory: String,
    device: String,
    inode: String,
    id: String,
    text: String,
}

fn invalid_export() -> io::Error {
    invalid("诊断摘要导出请求无效")
}

fn validate_report(text: &str) -> io::Result<()> {
    if text.len() > TEXT_LIMIT {
        return Err(invalid_export());
    }
    // 外部正文解析错误只回固定请求错误，不能回显其中的字段。
    let report: DiagnosticReport = serde_json::from_str(text).map_err(|_| invalid_export())?;
    if report.schema_version != SCHEMA_VERSION {
        return Err(invalid_export());
    }
    if let ReceiptSummary::Saved { counts, .. } = &report.receipt {
        validate_counts(counts)?;
    }
    // 只接收预览格式，不接受等价的数组、空白或转义可作为额外数据；仍写入原请求字节。
    if report_text(&report).map_err(|_| invalid_export())? != text {
        return Err(invalid_export());
    }
    Ok(())
}

fn validate_counts(counts: &[Count]) -> io::Result<()> {
    // 每个类别和状态只有一个非零计数；总量也不能超过可读取的回执。
    let total: u64 = counts.iter().map(|entry| u64::from(entry.count)).sum();
    if total > CACHE_LIMIT as u64
        || counts.iter().any(|entry| entry.count == 0)
        || counts.windows(2).any(|pair| pair[0].bucket() >= pair[1].bucket())
    {
        return Err(invalid_export());
    }
    Ok(())
}

fn decimal(value: &str) -> io::Result<u64> {
    // 不接收解析器可能接受的正号等非十进制字符。
    let number = value.parse();
    match number {
        Ok(number) if value.bytes().all(|b| b.is_ascii_digit()) => Ok(number),
        _ => Err(invalid_export()),
    }
}

// 文件名只能由宿主选定的规范随机 ID 派生，不接受路径或别名。
fn export_name(value: &str) -> io::Result<String> {
    let id = Uuid::parse_str(value).map_err(|_| invalid_export())?;
    if id.get_version_num() != 4
        || id.get_variant() != Variant::RFC4122
        || id.hyphenated().encode_lower(&mut Uuid::encode_buffer()) != value
    {
        return Err(invalid_export());
    }
    Ok(format!("ssmt4-diagnostic-{value}.json"))
}

fn save_failure() -> io::Error {
    // 操作错误不把所选目录、文件或底层错误原文带回窗口或日志。
    io::Error::other("无法保存诊断摘要")
}

// 宿主选定后目录仍可能被移走；打开的句柄必须匹配原目录身份。
fn selected(directory: &str) -> io::Result<File> {
    let path = Path::new(directory);
    if !path.is_absolute() || directory.split('/').any(|part| matches!(part, "." | "..")) {
        return Err(invalid_export());
    }
    open_existing(path).map_err(|_| save_failure())
}

fn export_directory(request: &ExportRequest) -> io::Result<File> {
    let expected = (decimal(&request.device)?, decimal(&request.inode)?);
    // 路径用于打开，而不是用于判断目录自用户确认以来是否仍是原对象。
    let dir = selected(&request.directory)?;
    let meta = dir.metadata().map_err(|_| save_failure())?;
    if (meta.dev(), meta.ino()) != expected {
        return Err(save_failure());
    }
    Ok(dir)
}

fn export_request<T: serde::de::DeserializeOwned>(input: impl Read) -> io::Result<T> {
    // 多留一字节识别截断，不能把超长请求的有效前缀视为完整输入。
    let mut bytes = Vec::new();
    input.take(DIAGNOSTIC_EXPORT_INPUT_LIMIT as u64 + 1).read_to_end(&mut bytes).map_err(|_| invalid_export())?;
    if bytes.len() > DIAGNOSTIC_EXPORT_INPUT_LIMIT {
        return Err(invalid_export());
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid_export())
}

pub(super) fn export(input: impl Read) -> io::Result<Value> {
    let request: ExportRequest = export_request(input)?;
    validate_report(&request.text)?;
    let name = export_name(&request.id)?;
    let dir = export_directory(&request)?;
    let status = publish(&dir, &name, &request.text)?;
    Ok(json!({ "status": status }))
}

fn publish(dir: &File, name: &str, text: &str) -> io::Result<&'static str> {
    // 目录在核对前已固定，名称由 UUID 派生；发布不替换任何既有条目。
    // 文件已发布但目录未同步时必须保留独立结果，不能诱导覆盖重试。
    match write_new_at(dir, name.as_ref(), |file| file.write_all(text.as_bytes())) {
        Ok(()) => Ok("saved"),
        Err(error) if published_unsynced(&error) => Ok("publishedUnsynced"),
        Err(_) => Err(save_failure()),
    }
}
