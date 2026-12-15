//! 编辑器提交原始基线和完整草稿。只把真正改动的字段应用到写锁内的最新记录。

use super::{
    super::{PROFILE_EDIT_LIMIT, options::Variable},
    ProfileWrite, check_groups, current, payload, with_legacy, write_lock,
};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    io::{self, Read},
};

const GROUPS: [&str; 3] = ["info", "launch", "runtime"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    // 必须明确携带 null 才表示首次保存。缺少 expected 不是有效请求。
    expected: Value,
    draft: Value,
    // 兼容旧版编辑请求。其默认值只用于核对旧字段集合，不能成为业务默认值。
    #[serde(default)]
    defaults: Value,
    replace: Vec<String>,
}

fn invalid() -> io::Error {
    io::Error::other("游戏配置编辑请求无效。")
}

// 缺省模型和草稿必须成对提供每一项可编辑字段，不能把客户端漏发的键误当成删除指令。
fn compare_object(a: &Map<String, Value>, b: &Map<String, Value>, compare: fn(&Value, &Value) -> bool) -> bool {
    a.len() == b.len() && a.iter().all(|(key, v)| b.get(key).is_some_and(|w| compare(v, w)))
}

// 原始基线不受此限制，可以缺字段或包含新版扩展。列表允许增删行，由保存时的启动校验检查内容。
fn same_shape(default: &Value, draft: &Value) -> bool {
    match (default, draft) {
        (Value::Object(a), Value::Object(b)) => compare_object(a, b, same_shape),
        _ => !default.is_null() && std::mem::discriminant(default) == std::mem::discriminant(draft),
    }
}

// JavaScript 重新编码时会把 1.0 变为 1。只在安全整数范围内放宽数值表示，避免把大整数舍入成相同值。
fn same_number(a: &serde_json::Number, b: &serde_json::Number) -> bool {
    let Some(n) = a.as_f64() else { return false };
    n.abs() < 9_007_199_254_740_992.0 && Some(n) == b.as_f64()
}

// 分组重置和整份导入比较原始对象时，也需要处理嵌套数值的表示差异。
fn equivalent(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => same_number(x, y),
        (Value::Object(x), Value::Object(y)) => compare_object(x, y, equivalent),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(a, b)| equivalent(a, b)),
        _ => false,
    }
}

impl Edit {
    fn read(input: impl Read, mut defaults: Value) -> io::Result<Self> {
        // serde 也能按位置从数组构造结构体。这里只接受带字段名的对象，防止基线和草稿混淆。
        let bytes = payload(input, PROFILE_EDIT_LIMIT)?;
        if !bytes.trim_ascii_start().starts_with(b"{") {
            return Err(invalid());
        }
        let mut edit: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if !edit.expected.is_null() {
            check_groups(edit.expected.as_object().ok_or_else(invalid)?)?;
        }
        edit.check_legacy(&mut defaults)?;
        edit.defaults = defaults;
        if !same_shape(&edit.defaults, &edit.draft) {
            return Err(invalid());
        }
        // 整份导入和分组重置有意替换指定范围，不能混用或重复指定。
        let groups = GROUPS.iter().filter(|name| edit.replaces(name)).count();
        if edit.replace != ["all"] && edit.replace.len() != groups {
            return Err(invalid());
        }
        Ok(edit)
    }

    // 兼容旧界面提交的字段子集。只采纳键集合，缺省值由当前档案决定。
    fn check_legacy(&self, defaults: &mut Value) -> io::Result<()> {
        if self.defaults.is_null() {
            super::editor::project(defaults, &self.draft)?;
            return Ok(());
        }
        if !GROUPS.iter().all(|name| self.draft[name].is_object()) || !same_shape(&self.defaults, &self.draft) {
            return Err(invalid());
        }
        if self.replace.is_empty() {
            super::editor::visible_fields(defaults, &self.draft);
        }
        Ok(())
    }

    fn replaces(&self, group: &str) -> bool {
        self.replace.iter().any(|name| name == group)
    }

    fn create(&self) -> Result<Value, Conflict> {
        // 行被删除时不能用陈旧草稿重新创建。首次保存也只在修改后创建记录。
        if !self.expected.is_null() {
            return Err(Conflict);
        }
        if equivalent(&self.draft, &self.defaults) {
            return Ok(Value::Null);
        }
        let mut created = self.draft.clone();
        // 首次保存封面、启动参数等普通字段时，模板的显示值不应产生加载器分配。
        let launch = &mut created["launch"];
        if !self.replaces("all")
            && !self.replaces("launch")
            && launch["migotoMode"] == self.defaults["launch"]["migotoMode"]
            && launch["migotoEnabled"] != true
            && launch["forceRenderer"] != true
            && let Some(fields) = launch.as_object_mut()
        {
            fields.retain(|key, _| key != "migotoMode");
        }
        Ok(created)
    }

    fn group(&self, key: &str, latest: &Value) -> Result<Option<Value>, Conflict> {
        if self.replaces(key) {
            return replace(&self.expected[key], &self.draft[key], &latest[key]).map(Some);
        }
        // 初次进入时还没有档案，别的入口已先保存的字段同样需要保留。缺失的基线按缺省值比较。
        let field = Field { expected: self.expected.get(key), draft: &self.draft[key], default: &self.defaults[key] };
        let current = latest.get(key);
        field.merge(current)
    }

    fn merge(&self, latest: &Value) -> Result<Value, Conflict> {
        if latest.is_null() {
            return self.create();
        }
        if self.replaces("all") {
            return replace(&self.expected, &self.draft, latest);
        }
        // 一组发生冲突即放弃整个候选对象，不把其他组的修改分批提交。
        let mut result = latest.clone();
        for key in GROUPS {
            if let Some(value) = self.group(key, latest)? {
                result[key] = value;
            }
        }
        Ok(result)
    }
}

#[derive(Debug, PartialEq)]
struct Conflict;

fn replace(expected: &Value, draft: &Value, latest: &Value) -> Result<Value, Conflict> {
    // 替换会移除范围内的扩展字段，因此必须比较完整原值，包括编辑器无法显示的部分。
    if equivalent(latest, draft) {
        return Ok(latest.clone());
    }
    if !equivalent(latest, expected) {
        return Err(Conflict);
    }
    Ok(draft.clone())
}

struct Field<'a> {
    expected: Option<&'a Value>,
    draft: &'a Value,
    default: &'a Value,
}

// 环境变量允许重名，优先按键值对识别未改的行。修改值后，只有名称在新旧列表中都唯一才沿用扩展。
type RowIndex<'a> = HashMap<(&'a str, Option<&'a str>), Option<usize>>;

fn row_keys(row: &Value) -> [(&str, Option<&str>); 2] {
    let name = row["key"].as_str().unwrap_or_default();
    [(name, Some(row["value"].as_str().unwrap_or_default())), (name, None)]
}

fn unique_rows(rows: &[Value]) -> RowIndex<'_> {
    // 同一个索引键出现第二次就记录为歧义，绝不取第一行或最后一行代替。
    let mut index = HashMap::new();
    for (position, row) in rows.iter().enumerate() {
        for key in row_keys(row) {
            index.entry(key).and_modify(|slot| *slot = None).or_insert(Some(position));
        }
    }
    index
}

fn previous_row(row: &Value, old: &RowIndex<'_>, new: &RowIndex<'_>) -> Option<usize> {
    // 没有可靠的对应关系时，宁可只保存界面字段，也不能将旧行扩展附到另一行。
    row_keys(row).into_iter().find_map(|key| {
        let (Some(Some(index)), Some(Some(_))) = (old.get(&key), new.get(&key)) else { return None };
        Some(*index)
    })
}

// 只在整张列表通过并发校验后补回扩展，不按行合并两端的并发编辑。
fn preserve_rows(latest: &[Value], draft: &[Value], updated: &mut [Value]) {
    let old = unique_rows(latest);
    let new = unique_rows(draft);
    for row in updated {
        let Some(from) = previous_row(row, &old, &new) else { continue };
        let (Some(row), Some(raw)) = (row.as_object_mut(), latest[from].as_object()) else { continue };
        // 编辑器提供的 key/value 优先，未知项只从事务内的原始行继承。
        for (key, value) in raw {
            row.entry(key).or_insert(value.clone());
        }
    }
}

impl Field<'_> {
    fn leaf(&self, latest: Option<&Value>) -> Result<Option<Value>, Conflict> {
        let expected = self.expected.unwrap_or(self.default);
        let current = latest.unwrap_or(self.default);
        // 未编辑、或另一入口已经提交相同值时，保留数据库中的完整表示。
        if self.matches(expected) || self.matches(current) {
            return Ok(None);
        }
        let mut updated = replace(expected, self.draft, current)?;
        if let (Some(rows), Some(draft), Some(output)) = (current.as_array(), self.draft.as_array(), updated.as_array_mut()) {
            preserve_rows(rows, draft, output);
        }
        Ok(Some(updated))
    }

    fn child(&self, key: &str) -> Field<'_> {
        let expected = self.expected.and_then(|v| v.get(key));
        Field { expected, draft: &self.draft[key], default: &self.default[key] }
    }

    // None 表示无需写这个字段，旧档案缺省的值也不物化。只有实际修改的子树才克隆原对象。
    fn merge(&self, latest: Option<&Value>) -> Result<Option<Value>, Conflict> {
        let Some(fields) = self.default.as_object() else { return self.leaf(latest) };
        let mut changes = Map::new();
        for key in fields.keys() {
            let current = latest.and_then(|v| v.get(key));
            if let Some(value) = self.child(key).merge(current)? {
                changes.insert(key.clone(), value);
            }
        }
        // 若并发写入把对象变成了标量，不能用旧结构覆盖它。
        if changes.is_empty() {
            return Ok(None);
        }
        let mut object = latest.cloned().unwrap_or_else(|| json!({}));
        object.as_object_mut().ok_or(Conflict)?.extend(changes);
        Ok(Some(object))
    }

    fn matches(&self, value: &Value) -> bool {
        // 环境变量按整个列表提交。界面只呈现 key/value；未修改的行要保留未知扩展与缺省写法。
        if !self.default.is_array() {
            return equivalent(value, self.draft);
        }
        matches!((Vec::<Variable>::deserialize(value), Vec::<Variable>::deserialize(self.draft)), (Ok(a), Ok(b)) if a == b)
    }
}

pub(in crate::server::game_launch) fn edit(db: &Connection, id: &str, input: impl Read) -> io::Result<Value> {
    let request = Edit::read(input, super::editor::defaults(db, id)?)?;
    let mut reply = Value::Null;
    with_legacy(db, id, |legacy| {
        let tx = write_lock(db)?;
        let latest = current(&tx, id, legacy)?.unwrap_or(Value::Null);
        // 校验和合并在同一个 IMMEDIATE 事务中完成，读入的最新值直到提交都不会被其他入口改变。
        let merged = request.merge(&latest);
        let conflict = merged.is_err();
        let changed = merged.as_ref().is_ok_and(|profile| *profile != latest);
        let profile = merged.unwrap_or(latest);
        if changed {
            ProfileWrite::persist((tx, id), &profile, legacy)?;
        }
        // 冲突和空操作都只返回当前快照，不清理部署、不推进恢复凭据、不删除旧文件。
        reply = json!({"profile":profile, "conflict":conflict});
        Ok(changed)
    })?;
    Ok(reply)
}

#[cfg(test)]
mod tests;
