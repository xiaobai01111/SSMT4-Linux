//! 缺失态不提供本地版本基线。整棵候选树从同一个提交构建，通过后一次改名发布。
//! 临时树不接管活动缓存；完成整棵树验证后才继承已固定的活动布局。

use super::{
    Access, Disk, Store, game,
    gate::{probe_version, read_index},
    git_source::{GitSource, Source},
    http_source::HttpSource,
    invalid,
    ledger::Ledger,
    manifest::{INDEX, PACKAGE, validate_remote},
    origins::Origins,
};
use crate::server::{
    database::Database,
    filesystem::UserDirs,
    metadata::{self, resources},
};
use serde_json::{Value, json};
use std::{io, path::Path};

mod staging;
pub(super) use staging::{reap_returned, staged_dirs};

pub(super) fn status() -> io::Result<Value> {
    let directory = UserDirs::current()?.data_dir().join("resource");
    let catalog = Origins::distribution()?;
    // 没有核验过的本地文件，不能把分发版本或旧游戏登记当作磁盘现状。
    Ok(json!({"missing":true,"directory":directory,"configuration":catalog.path,
        "sources":catalog.choices()?,"local":{"resources":{}},"localGames":{}}))
}

fn missing() -> io::Result<(Disk, Database)> {
    // 先取得活动目录锁并重新检查：用户已还原的树不应被之前页面上的按钮覆盖。
    match Store::access_user()? {
        Access::Missing(disk, db) if disk.is_empty()? => Ok((disk, db)),
        Access::Missing(_, _) => Err(invalid("资源目录非空，请先还原原目录，或备份并移开现有文件")),
        Access::Ready(_) => Err(invalid("资源目录已就绪，不需要全量恢复")),
    }
}

// 缺失目标和已选来源均通过检查后，才允许启动全量下载。
pub(super) fn remote(id: Option<&str>) -> io::Result<Value> {
    let destination = missing()?;
    let catalog = Origins::distribution()?;
    let origin = catalog.selected(id)?;
    // 旧来源的显式列表只涵盖一级清单，不足以证明固定提交中是否还有游戏包。
    if !origin.full_restore() {
        return Err(invalid("此来源不支持全量恢复：显式清单无法发现游戏包，请选择配置了含 {commit} 的 tree_url 的来源"));
    }
    let source = HttpSource::latest(origin)?;
    publish(destination, &source, &source.commit)
}

/// 本地适配器也只认固定提交中的普通文件，不能把工作树当作已校验候选。
pub(super) fn local(repo: &Path, reference: &str) -> io::Result<Value> {
    let destination = missing()?;
    let source = GitSource::pin(repo, reference)?;
    publish(destination, &source, source.commit_id())
}

fn download(source: &impl Source, stage: &Disk) -> io::Result<()> {
    let snapshot = read_index(source, probe_version(source, INDEX)?)?;
    // 本地 Git 恢复由固定提交授权，无须程序旁另有下载镜像配置。
    Origins::snapshot(&snapshot.bytes)?;
    let index = &snapshot.index;
    let mut ledger = Ledger::new(index.version);
    // 不比较本机和模板版本，每个索引条目都下载并验证该提交中的整份正文。
    for path in &index.files {
        let bytes = source.read_full_file(path)?;
        let version = validate_remote(path, &bytes).map_err(|e| io::Error::new(e.kind(), format!("验证 {path} 失败：{e}")))?;
        stage.replace(path, &bytes)?;
        ledger.set_version(path, version)?;
    }
    game::sync(source, stage)?;
    stage.replace(INDEX, &snapshot.bytes)?;
    stage.replace(PACKAGE, &ledger.to_bytes()?)
}

fn publish((mut old, db): (Disk, Database), source: &impl Source, commit: &str) -> io::Result<Value> {
    // 先核对同一固定提交中的 Runtime 批次。无效候选不能发布半份恢复树。
    let pending = super::runtime::prepare(source, commit, super::runtime::Approval::Direct)?;
    let stage = staging::Stage::begin(&old)?;
    download(source, &stage.disk)?;
    let (tree, packages) = if old.data().is_ok() && metadata::initialized()? {
        let before = resources::tree_value(old.root(), None)?;
        let after = resources::tree_value(stage.disk.root(), None)?;
        let tree = resources::prepare_tree(before.as_ref(), after.as_ref())?;
        (tree, game::prepare_tree_packages(stage.disk.root())?)
    } else {
        (None, Vec::new())
    };
    // 发布后让新根接管活动布局；关闭旧句柄，同时释放已经用完的私有游戏缓存锁。
    let mut disk = stage.publish(&old)?;
    disk.inherit_layout(&mut old);
    drop(old);
    let bundle = Path::new(super::templates::BUNDLE);
    let Access::Ready(store) = Store::access_parts(disk, db, bundle)? else {
        return Err(invalid("已发布的恢复目录未通过就绪检查"));
    };
    if tree.is_some() {
        resources::tree_value(store.disk.root(), None)
            .and_then(|actual| metadata::finish(tree, actual.as_ref()))
            .map_err(metadata::unprotected)?;
    }
    game::finish_tree_packages(&store.disk, packages).map_err(metadata::unprotected)?;
    let runtime_changed = super::runtime::publish(pending)
        .map_err(|error| io::Error::new(error.kind(), format!("普通资源已恢复，Runtime 未应用：{error}")))?;
    Ok(json!({"commit": commit, "changed": true, "restartRequired": runtime_changed, "package": store.package()?}))
}
