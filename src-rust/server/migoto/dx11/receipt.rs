//! 旧回执只用于兼容启动，不为撤销部署授予删除权限。
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Record {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    importer_id: Option<String>,
    installed: BTreeSet<String>,
    bridge_outputs: Vec<String>,
    // 保留包版本和历史扩展字段，迁移不得把它们抹掉。
    #[serde(flatten)]
    other: serde_json::Map<String, Value>,
}

pub(super) fn read(dir: &File, id: &str, mode: MigotoMode) -> io::Result<Option<Record>> {
    let invalid = || redeploy("3DMigoto 部署记录无效。");
    // 允许旧版完全没有记录，拒绝已有但不能解析的文件。
    let name = &storage()?.deployment_receipt;
    let Some(record) = task_cache::load::<Record>(dir, name.as_ref()).map_err(|_| invalid())? else { return Ok(None) };
    if record.version != 1 {
        return Err(invalid());
    }
    record.check_identity(id, mode)?;
    Ok(Some(record))
}

impl Record {
    fn check_identity(&self, id: &str, mode: MigotoMode) -> io::Result<()> {
        if self.importer_mismatch(id) {
            return Err(redeploy("已部署的 3DMigoto 导入器与游戏不匹配。"));
        }
        let loader = self.other.get("loader");
        if loader.is_some_and(|stored| stored.as_str() != Some(mode.folder())) {
            return Err(redeploy("部署登记的加载器与本次选择不匹配。"));
        }
        Ok(())
    }

    fn importer_mismatch(&self, id: &str) -> bool {
        // 旧回执省略来源时沿用原先的绑定检查，现代回执保留历史的大小写兼容。
        !id.is_empty() && self.importer_id.as_ref().is_some_and(|name| !name.is_empty() && !name.eq_ignore_ascii_case(id))
    }
}

// 早期 Bridge 生成的私有文件与后来直接随包安装的文件使用同一相对路径。
fn registered(record: &Record, name: &str, folder: &str) -> bool {
    let path = format!("{folder}/{name}");
    record.installed.contains(&path) || record.bridge_outputs.contains(&path)
}

pub(super) fn migrate(dir: &File, record: Option<Record>, (importer, verified): (&File, &libraries::Verified)) -> io::Result<()> {
    // 先确认全部缺项的权属再写入任何文件。无回执时只允许使用完整的部署。
    let layout = importer_layout()?;
    let unknown = verified.missing.iter().find(|name| !record.as_ref().is_some_and(|r| registered(r, name, &layout.folder)));
    if let Some(name) = unknown {
        return Err(redeploy(format!("3DMigoto 私有运行库缺少能确认归属的副本：{name}。")));
    }
    for name in &verified.missing {
        verified.restore(importer, name)?;
    }
    let Some(mut record) = record else { return Ok(()) };
    update(dir, &mut record)
}

// 只迁移已登记为输出且已经通过验签的三个库，不扫描任务目录。
fn update(dir: &File, record: &mut Record) -> io::Result<()> {
    let old = record.bridge_outputs.len();
    let layout = importer_layout()?;
    for name in &layout.libraries {
        let path = format!("{}/{name}", layout.folder);
        if record.bridge_outputs.contains(&path) {
            record.installed.insert(path);
        }
    }
    // 已停止生成旧日志。只保留旧回执上原有的日志记录和其余未知元数据。
    record.bridge_outputs.retain(|path| path == "bridge/bridge-output.log");
    if old != record.bridge_outputs.len() {
        task_cache::save(dir, storage()?.deployment_receipt.as_ref(), record)?;
    }
    Ok(())
}
