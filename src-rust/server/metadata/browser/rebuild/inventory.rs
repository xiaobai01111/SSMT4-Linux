//! 逐项核对可信备份，不能用预览载荷或同名文件授予写入权限。
use super::super::{
    identity::{BOOKMARKS, DRAFT, MODS, Origin},
    observation, payload,
};
use super::{Original, ProfileItem, ProfilePreview, Root};
use crate::server::metadata::{fixed::Store, invalid, objects, sql, witness::ObjectDirectory};
use rusqlite::{Connection, Row};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

pub(super) const SOURCE_BLOCKED: &str = "有 Chromium 记录无法匹配已登记的来源";
const TARGET_BLOCKED: &str = "有 Chromium 备份无法通过完整性或格式校验";
// 提交阶段只重读这份小目录；大对象只在发现作业及真正恢复时核对。
#[derive(Serialize)]
pub(super) struct Manifest {
    origins: BTreeSet<String>,
    heads: Vec<Head>,
    unresolved: bool,
    #[serde(skip)]
    credentials: BTreeMap<String, (&'static str, bool)>,
}

impl Manifest {
    // 未知的浏览器种类也要纳入核对，不能在筛选已支持目标时悄悄丢弃。
    pub(super) fn load(db: &Connection) -> io::Result<Self> {
        let origins = observation::origins(db)?;
        // 回执仍归原业务事务结算；不能以重建档案作为撤销那些回执的手段。
        let receipts = "SELECT EXISTS(SELECT 1 FROM receipts WHERE kind GLOB 'browser-*')";
        let unresolved = db.query_row(receipts, [], |r| r.get(0)).map_err(sql)?;
        let mut query = db.prepare(Head::QUERY).map_err(sql)?;
        let rows = query.query_map([], Head::from_row).map_err(sql)?;
        let heads = rows.collect::<rusqlite::Result<_>>().map_err(sql)?;
        Ok(Self { origins, heads, unresolved, credentials: BTreeMap::new() })
    }

    // 世代、空指针及上一版本都参与确认；报告的最近检查结果不能更新备份的见证。
    pub(super) fn fingerprint(&self, root: &Root, old: &str) -> io::Result<String> {
        Ok(objects::digest(&serde_json::to_vec(&("browser-profile-rebuild-v2", &root.key, old, self))?))
    }

    fn catalog(&self) -> BTreeMap<String, Origin<'_>> {
        self.origins.iter().filter_map(|address| Origin::new(address).ok().map(|origin| (origin.digest.clone(), origin))).collect()
    }

    pub(super) fn has_lost(&self, address: Option<&str>, held: &[(String, String, i64)]) -> io::Result<bool> {
        let origin = address.map(Origin::new).transpose()?;
        Ok(!self.unresolved
            && self.heads.iter().any(|head| {
                head.current.is_some()
                    && origin.as_ref().is_none_or(|o| o.owns(&head.kind, &head.key))
                    && !held.iter().any(|(kind, key, generation)| (kind, key, *generation) == (&head.kind, &head.key, head.generation))
            }))
    }
}

#[derive(Serialize)]
struct Head {
    kind: String,
    key: String,
    // 指针的历史世代也参与指纹；重复内容不允许沿用旧授权。
    format: i64,
    generation: i64,
    current: Option<String>,
    previous: Option<String>,
    inode: Option<(i64, i64)>,
}

// 同时钉住对象登记的 inode；仅有正确摘要的同名外部文件不是可信备份。
impl Head {
    const QUERY: &str = "SELECT h.kind,h.key,h.format,h.generation,h.current,h.previous,o.dev,o.ino
        FROM heads AS h LEFT JOIN objects AS o ON o.digest=h.current WHERE h.kind GLOB 'browser-*' ORDER BY h.kind,h.key";

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let kind = row.get(0)?;
        let key = row.get(1)?;
        let format = row.get(2)?;
        let generation = row.get(3)?;
        let current = row.get(4)?;
        let previous = row.get(5)?;
        let dev = row.get::<_, Option<i64>>(6)?;
        let ino = row.get(7)?;
        Ok(Self { kind, key, format, generation, current, previous, inode: dev.zip(ino) })
    }

    // SQLite 的空指针是删除凭据；JSON null 和伪造的删除对象均不能代替它。
    fn target(&self, objects: &ObjectDirectory, role: &str) -> io::Result<Option<Value>> {
        if self.format != 1 || self.generation < 1 {
            return Err(invalid(TARGET_BLOCKED));
        }
        let Some(digest) = &self.current else { return Ok(None) };
        let file = objects::verified(objects, digest)?;
        if self.inode != Some(objects.identity(&file)?) {
            return Err(invalid(TARGET_BLOCKED));
        }
        let value = payload::read_json(file)?;
        payload::validate(role, &value)?;
        Ok(Some(value))
    }

    // 已登记的摘要必须往返成同一个有效角色，不能用来源前缀补猜。
    fn resolve<'a, 'source>(&self, origins: &'a BTreeMap<String, Origin<'source>>) -> Result<(&'a Origin<'source>, String), &'static str> {
        // 摘要只用于查找；完整业务键仍要往返校验。
        let prefix = self.key.split(':').next().ok_or(SOURCE_BLOCKED)?;
        let origin = origins.get(prefix).ok_or(SOURCE_BLOCKED)?;
        let role = origin.indexed_role(&self.kind, &self.key).map_err(|_| SOURCE_BLOCKED)?;
        Ok((origin, role))
    }

    fn id(&self) -> io::Result<String> {
        // 独立于备份内容变化，供用户精确选择同来源的不同游戏草稿。
        Ok(objects::digest(&serde_json::to_vec(&("browser-profile-item-v1", &self.kind, &self.key))?))
    }
}
// 每个已登记来源都有一份预期状态，包括没有任何可信现值的来源。
pub(super) type Values = BTreeMap<String, Value>;
pub(super) type Targets = BTreeMap<String, Values>;
// 候选值与公开 ID 一起保留，执行时不用重新推导键或加载未选对象。
type Candidates = BTreeMap<String, BTreeMap<String, (String, Value)>>;

pub(super) struct Inventory {
    pub(super) preview: ProfilePreview,
    candidates: Candidates,
    heads: Vec<(String, (String, String, i64))>,
}

impl Inventory {
    pub(super) fn load(store: &Store, (root, old): (&Root, &str), original: Option<Original>) -> io::Result<Self> {
        // 历史观测仅补充凭据提示，不能让已裁剪的内容变成完整候选。
        let mut manifest = Manifest::load(&store.db)?;
        manifest.credentials = manifest
            .catalog()
            .into_values()
            .filter_map(|origin| match observation::credential_warning(&store.db, &origin, old) {
                Ok(Some(reason)) => Some(Ok((origin.address.to_owned(), reason))),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            })
            .collect::<io::Result<_>>()?;
        Self::from_manifest(&manifest, (root, old), (&store.objects, original))
    }

    pub(super) fn from_manifest(
        manifest: &Manifest,
        (root, old): (&Root, &str),
        (objects, original): (&ObjectDirectory, Option<Original>),
    ) -> io::Result<Self> {
        let preview = manifest.preview((root, old), original)?;
        let origins = manifest.catalog();
        let candidates = origins.values().map(|origin| (origin.address.into(), BTreeMap::new())).collect();
        let mut inventory = Self { preview, candidates, heads: Vec::new() };
        // 空指针是已确认删除，不属于可写候选。
        for head in manifest.heads.iter().filter(|head| head.current.is_some()) {
            inventory.add((objects, &origins), head)?;
        }
        inventory.preview.seal()?;
        Ok(inventory)
    }

    // 每条可信头单独判断，损坏的对象不会撤回其他候选的授权。
    fn add(&mut self, (objects, origins): (&ObjectDirectory, &BTreeMap<String, Origin<'_>>), head: &Head) -> io::Result<()> {
        let id = head.id()?;
        self.heads.push((id.clone(), (head.kind.clone(), head.key.clone(), head.generation)));
        let mut item = ProfileItem { id: None, origin: None, kind: head.public_kind(), reason: None, needs_configuration: false };
        match head.resolve(origins) {
            Err(reason) => item.reason = Some(reason.into()),
            Ok((origin, role)) => {
                let values = self.candidates.get_mut(origin.address).ok_or_else(|| invalid(SOURCE_BLOCKED))?;
                item.origin = Some(origin.address.into());
                item.reason = keep_candidate(head.target(objects, &role), (&mut item, values), (id, role));
            }
        }
        self.preview.items.push(item);
        Ok(())
    }

    pub(super) fn select(self, items: &[String]) -> (Targets, Vec<(String, String, i64)>, ProfilePreview) {
        // 保留空的来源组，以便发布前后检查其中没有未经确认的值。
        let selected = items.iter().map(String::as_str).collect::<BTreeSet<_>>();
        let targets = self
            .candidates
            .into_iter()
            .map(|(origin, values)| {
                let values = values.into_iter().filter_map(|(role, (id, value))| selected.contains(id.as_str()).then_some((role, value)));
                (origin, values.collect())
            })
            .collect();
        // 留下未选头的世代，后续逐项发布不能顺带替它结案。
        let held = self.heads.into_iter().filter_map(|(id, head)| (!selected.contains(id.as_str())).then_some(head)).collect();
        (targets, held, self.preview)
    }
}

impl Manifest {
    /// 来源或凭据缺失时仍列出原因；只展示经过校验的规范来源。
    fn preview(&self, (root, old): (&Root, &str), original: Option<Original>) -> io::Result<ProfilePreview> {
        let mut items = Vec::new();
        // 未能定位的来源没有可用的地址，显示层应按 null 本地化。
        for _ in self.origins.iter().filter(|address| Origin::new(address).is_err()) {
            items.push(ProfileItem {
                id: None,
                origin: None,
                kind: "browser",
                reason: Some(SOURCE_BLOCKED.into()),
                needs_configuration: false,
            });
        }
        // 同一来源可能同时有完整历史备份和无法归档的当前凭据。
        for (address, (reason, needs_configuration)) in &self.credentials {
            items.push(ProfileItem {
                id: None,
                origin: Some(address.clone()),
                kind: BOOKMARKS,
                reason: Some((*reason).into()),
                needs_configuration: *needs_configuration,
            });
        }
        let blocker = self.unresolved.then(|| "仍有未核销的 Chromium 保存回执，不能重建档案".into());
        Ok(ProfilePreview { items, blocker, fingerprint: String::new(), manifest: self.fingerprint(root, old)?, original })
    }
}

impl ProfilePreview {
    // 公开顺序固定；确认同时钉住每一项的可用状态，包括未选中的项。
    fn seal(&mut self) -> io::Result<()> {
        self.items.sort_unstable_by(|a, b| (&a.origin, a.kind, &a.id).cmp(&(&b.origin, b.kind, &b.id)));
        if self.items.iter().all(|item| item.id.is_none()) {
            self.blocker.get_or_insert_with(|| "没有可恢复的完整 Chromium 项目".into());
        }
        self.fingerprint = objects::digest(&serde_json::to_vec(&(&self.manifest, &self.original, &self.items, &self.blocker))?);
        Ok(())
    }
}

impl Head {
    // 未知索引种类不可回传给界面，归入浏览器通用故障。
    fn public_kind(&self) -> &'static str {
        [BOOKMARKS, MODS, DRAFT].into_iter().find(|kind| *kind == self.kind).unwrap_or("browser")
    }
}

// 需要重配的值不是完整候选，但相关游戏和原因仍可显示。
fn keep_candidate(
    saved: io::Result<Option<Value>>,
    (item, values): (&mut ProfileItem, &mut BTreeMap<String, (String, Value)>),
    (id, role): (String, String),
) -> Option<String> {
    let value = match saved {
        Ok(Some(value)) => value,
        Ok(None) => return item_reason(&role, Some(TARGET_BLOCKED)),
        Err(error) => return item_reason(&role, Some(&format!("{TARGET_BLOCKED}（{}）", error.kind()))),
    };
    item.needs_configuration = value.get("needsConfiguration").is_some();
    if item.needs_configuration {
        return item_reason(&role, Some("此备份包含未归档的凭据，不能完整恢复"));
    }
    let label = item_reason(&role, None);
    item.id = Some(id.clone());
    values.insert(role, (id, value));
    label
}

fn item_reason(role: &str, problem: Option<&str>) -> Option<String> {
    let Some(label) = draft_label(role) else { return problem.map(str::to_owned) };
    Some(match problem {
        Some(problem) => format!("{label}；{problem}"),
        None => label,
    })
}

// 游戏逻辑 ID 可帮助区分候选，草稿正文和用户命令行则从不出现在预览。
fn draft_label(role: &str) -> Option<String> {
    if role == "draft:preview" {
        return Some("预览草稿".into());
    }
    role.strip_prefix("draft:game:").map(|game| format!("游戏草稿：{game}"))
}
