//! 持久布局只由随包声明决定。发行镜像不能把部署、清理或缓存查询引向另一棵目录。
use super::{invalid, leaves};
use crate::server::game_install::{
    layout::TASK_DIRECTORY,
    manifest::{component_key, valid_id},
};
use serde::Deserialize;
use std::{io, sync::LazyLock};

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::server::migoto) struct Storage {
    pub root: String,
    // 这两个目录与直启任务编号同级，名称分别用于挂载收据和下载缓存。
    pub mounted: String,
    pub packages: String,
    pub payload: String,
    // 收据位于私有发布目录中，下载文件不能把正文发布为下载收据。
    pub deployment_receipt: String,
    pub package_receipt: String,
    pub direct_bridge: String,
}

impl Storage {
    fn validate(&self) -> io::Result<()> {
        leaves([&self.root, &self.mounted, &self.packages])?;
        // 任务是数字目录，保留至少一个字母以隔离各类发布槽。
        let directories = [&self.root, &self.mounted, &self.packages, &self.payload];
        if !directories.iter().all(|name| valid_id(&name.to_ascii_lowercase()) && name.bytes().any(|byte| byte.is_ascii_alphabetic()))
            || component_key(&self.root) == component_key(TASK_DIRECTORY)
        {
            return Err(invalid("随包 Mod 存储布局与任务目录冲突。"));
        }
        self.validate_members()
    }

    fn validate_members(&self) -> io::Result<()> {
        leaves([&self.payload, &self.package_receipt])?;
        leaves([&self.deployment_receipt, &self.direct_bridge])?;
        // JSON 收据与挂载槽中由宿主命名的无扩展名链接分属不同名称空间。
        let receipts = [&self.deployment_receipt, &self.package_receipt];
        if !receipts.iter().all(|name| name.ends_with(".json")) || !self.direct_bridge.to_ascii_lowercase().ends_with(".exe") {
            return Err(invalid("随包 Mod 存储布局的收据或桥接器可执行文件名无效。"));
        }
        Ok(())
    }
}

// 使用随包索引解析逻辑名，安装包移动后仍读取二进制旁的声明。
fn bundled() -> io::Result<Storage> {
    #[derive(Deserialize)]
    struct Declaration {
        storage: Storage,
    }
    let declaration: Declaration = crate::server::filesystem::runtime::bundled_runtime("artifactPolicy")?;
    declaration.storage.validate()?;
    Ok(declaration.storage)
}

pub(in crate::server::migoto) fn storage() -> io::Result<&'static Storage> {
    // 固定一次读出的布局，展示路径、部署和撤销不能观察到不同版本。
    static STORAGE: LazyLock<io::Result<Storage>> = LazyLock::new(bundled);
    STORAGE.as_ref().map_err(|error| invalid(format!("无法读取随包 Mod 存储布局：{error}")))
}

pub(super) fn check_active(active: Option<&Storage>) -> io::Result<&'static Storage> {
    let trusted = storage()?;
    // 缺省兼容旧版活动发行；一旦出现，就必须与随包目录及收据名称一致。
    if active.is_some_and(|value| value != trusted) {
        return Err(invalid("活动资源 artifactPolicy 的存储布局与随包声明不一致。"));
    }
    Ok(trusted)
}

#[cfg(test)]
mod tests;
