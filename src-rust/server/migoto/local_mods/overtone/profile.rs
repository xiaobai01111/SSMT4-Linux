//! 只编辑原生 v2 搭配表。保留未识别的设置、注释、部件选择和已有快捷槽。

use super::{catalog::Entry, invalid, read_text};
use crate::server::{
    filesystem::{write_at, write_new_at},
    migoto::artifacts::library,
    task_cache,
};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Write},
};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value, value};

pub(super) struct Profile {
    pub original: Option<String>,
    doc: DocumentMut,
}

fn malformed() -> io::Error {
    invalid("无法安全读取 Overtone v2 搭配文件，请检查版本、序号和所选条目。")
}

// 选项按原生 ID 对应，was 只是后来移动目录时供游戏参考的旧位置。
fn id(item: &Value) -> io::Result<&str> {
    let key = item.as_inline_table().and_then(|v| v.get("id")).and_then(Value::as_str);
    key.filter(|v| !v.is_empty()).ok_or_else(malformed)
}

fn selected(table: &Item) -> io::Result<&Array> {
    let items = table.get("selected").and_then(Item::as_array);
    items.ok_or_else(malformed)
}

// 模板和用户搭配共用版本、序号与体积限制。未识别的已有字段必须保留。
fn document(text: &str) -> io::Result<DocumentMut> {
    if text.len() > super::LIMIT as usize {
        return Err(malformed());
    }
    let doc = text.parse::<DocumentMut>().map_err(|_| malformed())?;
    // 只接受当前可编辑的协议版本，负序号无法用于判定更新先后。
    let version = doc.get("version").and_then(Item::as_integer);
    let serial = doc.get("serial").and_then(Item::as_integer).ok_or_else(malformed)?;
    if version != Some(2) || serial < 0 {
        return Err(malformed());
    }
    Ok(doc)
}

fn empty_document(text: &str) -> io::Result<DocumentMut> {
    let doc = document(text)?;
    // 新建前拒绝非零序号、预选条目、来源和任何额外表，不能让初始配置暗中启用 Mod。
    let drawn = doc.get("drawn").ok_or_else(malformed)?;
    let table = drawn.as_table().ok_or_else(malformed)?;
    if doc.as_table().len() != 3 || doc["serial"].as_integer() != Some(0) || table.len() != 1 || !selected(drawn)?.is_empty() {
        return Err(malformed());
    }
    Ok(doc)
}

impl Profile {
    // 只有文件不存在才使用空模板。现有搭配损坏时不能覆盖或静默重置。
    pub fn read(root: Option<&File>) -> io::Result<Self> {
        let settings = library()?;
        let original = root.map(|dir| read_text(dir, &settings.profile)).transpose()?.flatten();
        let doc = match &original {
            Some(text) => document(text)?,
            None => empty_document(&settings.empty)?,
        };
        Ok(Self { original, doc })
    }

    // 缺失搭配不等于全选，重复引用可能表示不同部件，启用计数按 ID 去重。
    pub fn enabled(&self) -> io::Result<BTreeSet<String>> {
        let drawn = self.doc.get("drawn").ok_or_else(malformed)?;
        selected(drawn)?.iter().map(|item| Ok(id(item)?.to_owned())).collect()
    }

    // 没有保存过方案时，运行库会省略整个 preset 表。
    pub fn names(&self) -> io::Result<Vec<String>> {
        let Some(presets) = self.doc.get("preset") else { return Ok(Vec::new()) };
        let items = presets.as_table().ok_or_else(malformed)?;
        Ok(items.iter().map(|(name, _)| name.to_string()).collect())
    }

    pub fn current(&self) -> Option<&str> {
        let source = self.doc.get("drawn")?.get("from")?;
        source.as_str()
    }

    // from 只标识当前仍与某个方案完全一致的搭配，手动改动后允许该键不存在。
    fn detach(&mut self) -> io::Result<()> {
        let drawn = self.doc["drawn"].as_table_mut().ok_or_else(malformed)?;
        let previous = drawn.remove("from");
        if previous.is_some_and(|item| !item.is_str()) {
            return Err(malformed());
        }
        Ok(())
    }

    pub fn toggle(&mut self, entry: &Entry, enabled: bool) -> io::Result<()> {
        let drawn = &mut self.doc["drawn"];
        let items = drawn["selected"].as_array_mut().ok_or_else(malformed)?;
        // 手动改动脱离当前方案，只修改目标引用，不覆盖同一角色的其他部件。
        if enabled {
            let mut row = InlineTable::new();
            row.insert("id", Value::from(&entry.id));
            row.insert("was", Value::from(&entry.relative_path));
            items.push(row);
        } else {
            items.retain(|item| id(item).ok() != Some(entry.id.as_str()));
        }
        self.detach()
    }

    pub fn apply(&mut self, name: &str) -> io::Result<()> {
        let preset = self.doc.get("preset").and_then(|p| p.get(name)).ok_or_else(malformed)?;
        let items = selected(preset)?.clone();
        // 整组选项一起复制，不能把 pieces、开关或其他扩展字段降级成一组 ID。
        self.doc["drawn"]["selected"] = value(items);
        self.doc["drawn"]["from"] = value(name);
        self.enabled().map(drop)
    }

    // 字节上限与 IPC 一致。保存必须另起名称，不能用同名键覆盖玩家的方案。
    fn check_name(name: &str) -> io::Result<()> {
        if name.trim() != name || !(1..=128).contains(&name.len()) || name.chars().any(char::is_control) {
            return Err(invalid("搭配名称无效。"));
        }
        Ok(())
    }

    pub fn save_as(&mut self, name: &str) -> io::Result<()> {
        let items = selected(&self.doc["drawn"])?.clone();
        let presets = self.doc.entry("preset").or_insert(Item::Table(Table::new())).as_table_mut().ok_or_else(malformed)?;
        Self::check_name(name)?;
        if presets.contains_key(name) {
            return Err(invalid("请使用新的有效搭配名称。"));
        }
        // 新方案不占用玩家已有的快捷槽。
        let mut preset = Table::new();
        preset.insert("selected", value(items));
        presets.insert(name, Item::Table(preset));
        self.doc["drawn"]["from"] = value(name);
        Ok(())
    }

    pub fn delete(&mut self, name: &str) -> io::Result<()> {
        let removed = self.doc.get_mut("preset").and_then(Item::as_table_mut).and_then(|table| table.remove(name));
        if removed.is_none() {
            return Err(malformed());
        }
        // 删除当前方案不卸下已经穿戴的部件。
        if self.current() == Some(name) {
            self.detach()?;
        }
        Ok(())
    }

    // 库可能刚刚初始化，也可能丢失了搭配文件。只有前者允许新建空表。
    fn require_fresh(root: &File) -> io::Result<()> {
        let mut parent = root.try_clone()?;
        // 声明只提供目录分量。路径逐层从原生库句柄打开，不允许穿过挂载点和链接。
        for leaf in &library()?.recovery {
            let Some(dir) = super::super::optional(task_cache::local_child(&parent, leaf.as_ref()))? else { return Ok(()) };
            parent = dir;
        }
        if std::fs::read_dir(crate::server::filesystem::descriptor(&parent))?.next().transpose()?.is_some() {
            return Err(invalid("原生搭配文件缺失，请先让 Overtone 恢复备份。"));
        }
        Ok(())
    }

    // 执行写入前重读原文，序号溢出和外部修改都必须中止本次操作。
    pub fn persist(mut self, root: &File) -> io::Result<()> {
        let settings = library()?;
        let serial = self.doc["serial"].as_integer().and_then(|old| old.checked_add(1)).ok_or_else(malformed)?;
        self.doc["serial"] = value(serial);
        let next = self.doc.to_string();
        if next.len() > super::LIMIT as usize || read_text(root, &settings.profile)? != self.original {
            return Err(super::stale());
        }
        // 备份只保留上一份，避开运行库自己的轮换目录；替换时不跟随外部链接。
        if let Some(previous) = self.original {
            write_at(root, settings.backup.as_ref(), |file| file.write_all(previous.as_bytes()))?;
            write_at(root, settings.profile.as_ref(), |file| file.write_all(next.as_bytes()))
        } else {
            Self::require_fresh(root)?;
            write_new_at(root, settings.profile.as_ref(), |file| file.write_all(next.as_bytes()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn template_is_empty_and_does_not_weaken_user_profile_compatibility() -> anyhow::Result<()> {
        // 文件尚未创建时也需要有完整的初始版本及空选择表。
        let profile = Profile::read(None)?;
        assert!(profile.original.is_none());
        assert!(profile.enabled()?.is_empty());
        assert!(profile.names()?.is_empty());
        assert_eq!(profile.current(), None);
        assert!(empty_document("# blank\nversion=2\nserial=0\n[drawn]\nselected=[]").is_ok());
        for input in [
            "version=2\nserial=0",
            "version=2\nserial=0\n[drawn]\nselected=''",
            "version=3\nserial=0\n[drawn]\nselected=[]",
            "version=2\nserial=0\n[drawn]\nselected=[{id='a'}]",
            "version=2\nserial=0\n[drawn]\nselected=[]\nfrom='a'",
            "version=2\nserial=0\n[drawn]\nselected=[]\n[preset]",
        ] {
            assert!(empty_document(input).is_err(), "{input}");
        }
        // 用户搭配可包含更高序号、已选内容和运行库新增字段，不能当作初始模板。
        let saved = "version=2\nserial=9\n[drawn]\nselected=[{id='a'}]\ncustom=true";
        assert!(document(saved).is_ok());
        assert!(empty_document(saved).is_err());
        Ok(())
    }

    #[test]
    fn missing_profile_with_recovery_data_never_creates_a_replacement() -> anyhow::Result<()> {
        let temp = tempfile::tempdir().context("创建原生库恢复测试目录")?;
        let root = File::open(temp.path()).context("固定测试原生库目录")?;
        let settings = library()?;
        let mut directory = root.try_clone()?;
        for name in &settings.recovery {
            directory = task_cache::child(&directory, name.as_ref())?;
        }
        // 即使只剩运行库内部备份，也不能用模板覆盖用户原有搭配。
        write_new_at(&directory, "history".as_ref(), |file| file.write_all(b"player"))?;
        let profile = Profile::read(Some(&root)).context("读取缺少搭配文件的原生库")?;
        let failure = profile.persist(&root).expect_err("必须保留原生库备份");
        assert_eq!(failure.kind(), io::ErrorKind::InvalidData);
        assert!(read_text(&root, &settings.profile)?.is_none());
        assert_eq!(read_text(&directory, "history")?.as_deref(), Some("player"));
        Ok(())
    }
}
