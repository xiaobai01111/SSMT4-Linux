//! 把可信正文和现场证据投影成预览提示；预览不返回正文或私有路径。
use super::super::{Item, directions, directory_imports, fixed::Store, installs, invalid, objects, scan::Row};
use serde_json::Value;
use std::{collections::BTreeMap, io};

pub(super) const PROFILE: &str = "game_launch_profiles";

#[derive(Default)]
pub(super) struct Proof {
    pub installation: Option<String>,
    pub runtime_refs: Vec<String>,
}

pub(super) struct Evidence<'a> {
    store: &'a Store,
    // 原安装的完整性由数据库投影检查，未归档的原件也可以引用这份现场证明。
    originals: BTreeMap<(&'a str, &'a str), &'a Item>,
}

impl<'a> Evidence<'a> {
    pub fn new(store: &'a Store, items: &'a [Item]) -> Self {
        let originals = items.iter().map(|item| ((item.kind.as_str(), item.key.as_str()), item)).collect();
        Self { store, originals }
    }

    pub fn has_original(&self, kind: &str, key: &str) -> bool {
        self.originals.contains_key(&(kind, key))
    }

    pub fn verify(&self, row: &Row, action: &str) -> io::Result<Proof> {
        match row.kind.as_str() {
            PROFILE => self.profile(row, action),
            directory_imports::KIND => self.binding(row, action),
            kind if action == "restore" && installs::is_kind(kind) => self.installation(row),
            _ => Ok(Proof::default()),
        }
    }

    fn profile(&self, row: &Row, action: &str) -> io::Result<Proof> {
        if action == "restore" {
            return self.trusted(row).map(|value| profile(&value));
        }
        // 无可信代次时只展示同一行的已核验源配置，不借相似游戏的版本填空。
        let original = self.originals.get(&(PROFILE, row.key.as_str()));
        Ok(original.map(|item| profile(&item.value)).unwrap_or_default())
    }

    fn binding(&self, row: &Row, action: &str) -> io::Result<Proof> {
        // 从原库补取绑定时仍要重新核对外盘或启动器收据。
        match action {
            "original" => import(self.originals[&(row.kind.as_str(), row.key.as_str())]),
            "restore" => self.trusted_import(row),
            _ => Ok(Proof::default()),
        }
    }

    fn trusted_import(&self, row: &Row) -> io::Result<Proof> {
        // 现场仍有一个不同属主时，不把恢复旧登记解释为覆盖新登记的授权。
        if row.actual.is_some() && row.actual != row.trusted {
            return Err(invalid("已有不同的外部目录绑定，不能覆盖"));
        }
        import(&self.item(row)?)
    }

    fn installation(&self, row: &Row) -> io::Result<Proof> {
        directions::validate_target(&self.item(row)?)?;
        Ok(Proof::default())
    }

    fn item(&self, row: &Row) -> io::Result<Item> {
        let value = self.trusted(row)?;
        Ok(Item { kind: row.kind.clone(), key: row.key.clone(), value })
    }

    fn trusted(&self, row: &Row) -> io::Result<Value> {
        // 比较器已核对正文的子件，另读正文只为验证宿主领域证据或投影展示值。
        let digest = row.trusted.as_deref().ok_or_else(|| invalid("缺少可信的业务对象"))?;
        objects::value(&self.store.db, &self.store.objects, digest)
    }
}

fn import(item: &Item) -> io::Result<Proof> {
    // 独立导入没有受管安装依赖；关联只接受同游戏、同任务号的原收据。
    directions::validate_target(item)?;
    Ok(Proof { installation: directory_imports::required_installation(item)?, runtime_refs: Vec::new() })
}

fn profile(value: &Value) -> Proof {
    let runtime = &value["profile"]["runtime"];
    // 原生启动忽略全部兼容组件设置，即使旧配置还保存以前用过的版本。
    if runtime["mode"] == "native" {
        return Proof::default();
    }
    let runtime_refs = [("proton", "Proton"), ("dxvk", "DXVK"), ("vkd3d", "VKD3D")]
        .into_iter()
        .filter_map(|(kind, label)| runtime_version(kind, runtime[kind]["version"].as_str()?).map(|version| format!("{label}: {version}")))
        .collect();
    Proof { installation: None, runtime_refs }
}

fn runtime_version<'a>(kind: &str, version: &'a str) -> Option<&'a str> {
    // 仅展示显式选择；默认、内置和禁用不表示另外安装一个依赖。
    match version {
        "ge" | "experimental" if kind == "proton" => Some(version),
        "custom" if kind == "proton" => Some("自定义目录"),
        mode if mode.starts_with("path:") => Some("外部登记"),
        mode => mode.strip_prefix("local:").filter(|id| public_version(id)),
    }
}

fn public_version(id: &str) -> bool {
    // 不把手填绝对路径、控制字符或无界文本带进报告。
    !id.is_empty() && id.len() <= 120 && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-+._".contains(&byte))
}
