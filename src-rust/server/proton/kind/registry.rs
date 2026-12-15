//! 一次读入完整资源快照，验证持久身份、发布目录和外部登记的全局归属。

use super::{Archive, Component};
use serde::Deserialize;
use std::{collections::HashSet, hash::Hash, io, sync::OnceLock};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Registry {
    version: u8,
    libraries: Vec<Component>,
}

// 进程在切换活动资源前固定当前快照，下载中不会改变身份和锁的对应关系。
pub(super) fn current() -> io::Result<&'static [Component]> {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    let registry = match REGISTRY.get() {
        Some(value) => value,
        // 读取失败时仍允许明确恢复后的进程调用重新解析。
        None => {
            let value = Registry::read()?;
            REGISTRY.get_or_init(|| value)
        }
    };
    Ok(&registry.libraries)
}

// 独立交付预检直接解析显式候选，不把拟发布声明放入进程当前的快照。
pub(crate) fn executable_candidates() -> io::Result<HashSet<String>> {
    let registry = Registry::read()?;
    let executable = |item: &Component| matches!(item.archive, Archive::Executable { .. });
    Ok(registry.libraries.into_iter().filter(executable).map(|item| item.storage).collect())
}

impl Registry {
    fn read() -> io::Result<Self> {
        let registry: Self = crate::distribution::runtime("componentLibraries")?;
        if registry.version != 1 || !(1..=32).contains(&registry.libraries.len()) {
            return Err(invalid("版本不受支持、没有声明版本库或组件数超出上限"));
        }
        for component in &registry.libraries {
            component.validate()?;
        }
        registry.validate_ownership()?;
        Ok(registry)
    }

    fn validate_ownership(&self) -> io::Result<()> {
        // 标识区分大小写的语法由单项校验保证，各文件系统名称则按同一大小写比较。
        let identity = [("公开标识", self.unique(|item| item.public_id.as_str())), ("持久标识", self.unique(|item| item.storage.as_str()))];
        let layout = [
            ("安装目录", self.unique(|item| item.directory.to_ascii_lowercase())),
            ("安装收据", self.unique(|item| item.marker.to_ascii_lowercase())),
            ("版本清单", self.unique(|item| item.source.to_ascii_lowercase())),
        ];
        require_unique(identity)?;
        require_unique(layout)?;
        // 安装向导和旧外部导入登记目前各只有一个后端入口。
        self.validate_roles()?;
        self.validate_aliases()
    }

    // 单个组件独立声明这两个可选角色，聚合阶段再保证它们不发生竞争。
    fn validate_roles(&self) -> io::Result<()> {
        let setups = self.libraries.iter().filter(|item| item.setup).count();
        let imports = self.libraries.iter().filter(|item| item.external_discovery).count();
        require_unique([("安装向导", setups <= 1), ("外部导入登记", imports <= 1)])
    }

    fn unique<'a, Key: Eq + Hash>(&'a self, key: impl Fn(&'a Component) -> Key) -> bool {
        let mut seen = HashSet::new();
        self.libraries.iter().all(|item| seen.insert(key(item)))
    }

    fn validate_aliases(&self) -> io::Result<()> {
        let stores: HashSet<_> = self.libraries.iter().map(|item| item.storage.as_str()).collect();
        for item in &self.libraries {
            let directory = item.directory.to_ascii_lowercase();
            // 跨类别的公开标识和旧目录必须保留给它们各自的持久身份。
            if occupied(&stores, &item.storage, &item.public_id) || occupied(&stores, &item.storage, &directory) {
                return Err(invalid(&format!("{} 的公开标识或目录占用了另一组件的持久标识", item.public_id)));
            }
        }
        Ok(())
    }
}

// 错误指出冲突所在的索引，不用试探同一物理目录来确认重名。
fn require_unique<const N: usize>(checks: [(&str, bool); N]) -> io::Result<()> {
    match checks.into_iter().find(|(_, unique)| !unique) {
        Some((field, _)) => Err(invalid(&format!("{field}被多个组件占用"))),
        None => Ok(()),
    }
}

fn occupied(stores: &HashSet<&str>, owner: &str, name: &str) -> bool {
    name != owner && stores.contains(name)
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("运行模块 componentLibraries：{reason}"))
}
