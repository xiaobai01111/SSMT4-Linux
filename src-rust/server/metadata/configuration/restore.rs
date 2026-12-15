//! 预检只读取；实际还原持活动配置目录的排他锁，并在覆盖前保全同卷原件。
//! 恢复请求按业务 scope 定位文件；归档没有权限给出绝对写入路径。

use super::{ABSENT, Item, Ticket, excluded, invalid, observation::Live, private_field, scope};
use crate::server::{
    config::{Config, Scope, Settings, game, home_games, read_global_for_merge, validation::render_document},
    filesystem::{FileMark, open_child, open_existing},
    metadata::objects,
    metadata::plan::{ReadOnly, StageBudget, stale},
};
use std::{ffi::OsStr, fs::File, io, path::Path};

// 待写入的文档已按当前格式重编码；`None` 表示经校验的删除后态。
struct Publication {
    parent: File,
    live: Option<Live>,
    text: Option<String>,
}

impl Publication {
    // 历史选择固定父目录与完整原件；任何凭据或正文编辑都会使确认过期。
    fn previous_witness(&self) -> io::Result<String> {
        if self.live.as_ref().is_some_and(|live| !live.mark.ordinary_leaf()) {
            return Err(stale());
        }
        let parent = FileMark::capture(&self.parent)?.identity;
        let live = self.live.as_ref().map(|live| (&live.mark, objects::digest(&live.bytes)));
        Ok(objects::digest(&serde_json::to_vec(&(parent, live))?))
    }
}

// 预检不得创建 games；仅准备发布非删除候选时允许创建它。
pub(super) fn target(root: &File, scope: Scope<'_>, create: bool) -> io::Result<Option<(File, String)>> {
    let Scope::Game(id) = scope else { return Ok(Some((root.try_clone()?, "global.conf".into()))) };
    let games = match game::open_directory(root) {
        Ok(dir) => dir,
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        Err(_) if !create => return Ok(None),
        Err(_) => open_child(root, Path::new("games")).map_err(|error| ReadOnly::Config.classify(error))?,
    };
    Ok(Some((games, format!("{id}.conf"))))
}

fn private(scope: Scope<'_>, key: &str, value: &str) -> bool {
    excluded(scope, key) || private_field(key, value)
}

// 归档字段在合并现场私密字段前再次验证，既拒绝错置归属也拒绝私密副本。
fn archived_fields(item: &Item, scope: Scope<'_>) -> io::Result<Settings> {
    if item.value["scope"].as_str() != Some(item.key.as_str()) {
        return Err(invalid());
    }
    let fields: Settings = serde_json::from_value(item.value["fields"].clone()).map_err(|_| invalid())?;
    if scope == Scope::Global && home_games::recovery_fields(&fields).as_ref() != Some(&fields) {
        return Err(invalid());
    }
    if fields.iter().any(|(key, value)| private(scope, key, value)) {
        return Err(invalid());
    }
    Config::validate(scope, &fields).map_err(|_| invalid())?;
    Ok(fields)
}

// 首页只获准改关系字段；主题、路径、私有字段均取自同一份已固定的现场字节。
fn render_home(fields: Option<Settings>, live: Option<&Live>) -> io::Result<Option<String>> {
    if live.is_none() && fields.is_none() {
        return Ok(None);
    }
    let mut merged = live
        .map(|v| {
            let text = std::str::from_utf8(&v.bytes).map_err(|_| invalid())?;
            read_global_for_merge(text).map_err(|_| invalid())
        })
        .transpose()?
        .unwrap_or_default();
    merged.retain(|key, _| !home_games::is_field(key));
    merged.extend(fields.unwrap_or_default());
    render_document(Scope::Global, &merged).map(Some)
}

fn restorable_game_fields(live: &Live, writing: bool) -> io::Result<Option<&Settings>> {
    match &live.fields {
        Ok(fields) => Ok(Some(fields)),
        // 公开字段可在损坏原件旁恢复，不能借删除操作清掉无法核对的原件。
        Err(_) if writing && live.is_corrupted() && live.mark.ordinary_leaf() => Ok(None),
        Err(_) => Err(invalid()),
    }
}

fn render_game(scope: Scope<'_>, fields: Option<Settings>, live: Option<&Live>) -> io::Result<Option<String>> {
    let current = live.map(|v| restorable_game_fields(v, fields.is_some())).transpose()?.flatten();
    let mut protected = current.into_iter().flatten().filter(|(k, v)| private(scope, k, v));
    let Some(mut fields) = fields else {
        if protected.next().is_some() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Remove live configuration credentials separately"));
        }
        return Ok(None);
    };
    for (key, value) in protected {
        // 键冲突时拒绝整个候选，不能默默选择可信载荷里的同名值。
        if fields.insert(key.clone(), value.clone()).is_some() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Existing configuration credentials must be retained"));
        }
    }
    render_document(scope, &fields).map(Some)
}

// 先解码可信候选再检查活动文件。无效归档不能创建空目录或留下半成品。
fn publication(root: &File, item: &Item, create: bool) -> io::Result<Option<Publication>> {
    if item.value["formatVersion"] != 1 {
        return Err(invalid());
    }
    let deleted = item.value["deleted"] == true;
    let scope = scope(item)?;
    let fields = (!deleted).then(|| archived_fields(item, scope)).transpose()?;
    let Some((parent, name)) = target(root, scope, create && !deleted)? else { return Ok(None) };
    let live = Live::observe(&parent, OsStr::new(&name), scope)?;
    let text = match scope {
        Scope::Global => render_home(fields, live.as_ref())?,
        Scope::Game(_) => render_game(scope, fields, live.as_ref())?,
    };
    Ok(Some(Publication { parent, live, text }))
}

fn check_witness(witness: Option<&str>, live: Option<&Live>) -> io::Result<()> {
    // 报告不能以缺失见证授权有文件的位置，也不能省略对此位置的确认。
    (witness == Some(live.map_or(ABSENT, |v| v.witness.as_str()))).then_some(()).ok_or_else(stale)
}

// 可移植选项确认完整原件，不只固定将在后续合并的配置字段。
pub(in crate::server::metadata) fn portable_source(root: &File, item: &Item) -> io::Result<(Option<serde_json::Value>, String, String)> {
    let candidate = publication(root, item, false)?.ok_or_else(stale)?;
    let original = candidate.previous_witness()?;
    let (current, witness) = candidate.live.map_or_else(|| (None, ABSENT.into()), |live| (live.projection, live.witness));
    Ok((current, witness, original))
}

pub(in crate::server::metadata) fn preflight(config: &Path, item: &Item) -> io::Result<()> {
    publication(&open_existing(config)?, item, false).map(drop)
}

pub(in crate::server::metadata) fn previous_witness(root: &File, item: &Item, witness: Option<&str>) -> io::Result<String> {
    // 只确认已有的目标父目录。空文件位也必须绑定该目录，不能用 cfg1:absent 授权任意同名路径。
    if item.value["deleted"] == true {
        return Err(stale());
    }
    let candidate = publication(root, item, false)?.ok_or_else(stale)?;
    check_witness(witness, candidate.live.as_ref())?;
    candidate.previous_witness()
}

// 恢复协调者持布局独占租约；这里不再调用会重入共享租约的 Config 入口。
pub(in crate::server::metadata) fn preflight_write(
    root: &File,
    (item, witness): (&Item, Option<&str>),
    budget: &mut StageBudget,
) -> io::Result<()> {
    let candidate = publication(root, item, false)?;
    check_witness(witness, candidate.as_ref().and_then(|p| p.live.as_ref()))?;
    match candidate {
        Some(p) if p.live.is_some() || p.text.is_some() => {
            super::read_only(item).check(&p.parent)?;
            budget.include(&p.parent, p.text.as_deref(), false)
        }
        None if item.value["deleted"] != true => budget_missing_target(root, item, budget),
        _ => Ok(()),
    }
}

fn budget_missing_target(root: &File, item: &Item, budget: &mut StageBudget) -> io::Result<()> {
    // 游戏目录缺失时估算父目录和候选；预检仍不创建目录。
    ReadOnly::Config.check(root)?;
    let scope = scope(item)?;
    let text = render_document(scope, &archived_fields(item, scope)?)?;
    budget.include(root, Some(&text), true)
}

// 选择时的投影与身份必须在配置锁内再次匹配；暂存清单落盘前不移开原件。
pub(in crate::server::metadata) fn restore(
    root: &File,
    (item, (witness, historical)): (&Item, (Option<&str>, Option<&str>)),
    remember: impl FnOnce(&Ticket) -> io::Result<()>,
) -> io::Result<()> {
    root.lock()?;
    let Some(p) = publication(root, item, historical.is_none() && witness == Some(ABSENT))? else {
        return if historical.is_some() { Err(stale()) } else { check_witness(witness, None) };
    };
    check_witness(witness, p.live.as_ref())?;
    if let Some(expected) = historical
        && (item.value["deleted"] == true || p.previous_witness()? != expected)
    {
        return Err(stale());
    }
    if p.live.is_none() && p.text.is_none() {
        return Ok(());
    }
    let reason = super::read_only(item);
    reason.check(&p.parent)?;
    let ticket = Ticket::stage(&p.parent, scope(item)?, (p.live, p.text.as_deref())).map_err(|error| reason.classify(error))?;
    // 先持久化协调者的票据，再允许改名；中断后仍能定位同一暂存目录。
    remember(&ticket)?;
    ticket.publish(root, item)
}

// 同一票据续跑仍和正常配置写者互斥。
pub(in crate::server::metadata) fn resume(root: &File, item: &Item, ticket: &Ticket) -> io::Result<()> {
    root.lock()?;
    ticket.publish(root, item)
}
