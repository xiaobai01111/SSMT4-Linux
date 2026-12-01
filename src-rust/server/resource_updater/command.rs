//! 桌面按当前配置选择更新源，本地 Git 命令共用相同的检测与发布流程。

use super::{
    Access, Disk, Store, game,
    git_source::GitSource,
    http_source::HttpSource,
    invalid, manifest,
    origins::Origins,
    preview::{self, Local, Remote},
    publish, require_installed_resources, restore,
};
use std::{
    ffi::{OsStr, OsString},
    io,
    path::Path,
};

// 桌面内部状态、列表及图像回执不属于公开的资源维护用法。
pub const RESOURCE_UPDATE_USAGE: &[&str] = &[
    "SSMT4-Linux resource-update status",
    "SSMT4-Linux resource-update check [来源 id]",
    "SSMT4-Linux resource-update apply <提交号> [来源摘要]",
    "SSMT4-Linux resource-update restore [来源 id]",
    "SSMT4-Linux resource-update <check-local-git|local-git|restore-local-git> <仓库目录> <引用>",
];

fn status(action: &str) -> io::Result<serde_json::Value> {
    if action == "games" {
        return game::list();
    }
    if action == "edit-sources" {
        return Ok(serde_json::to_value(source_path()?)?);
    }
    if action == "desktop-status" {
        return match Store::access_user()? {
            Access::Missing(_, _) => restore::status(),
            Access::Ready(store) => desktop_status(store),
        };
    }
    Ok(serde_json::to_value(Store::for_user()?.ledger)?)
}

fn source_path() -> io::Result<std::path::PathBuf> {
    let Some(root) = crate::development_resources() else { return Origins::config_path() };
    // 只交给编辑器已存在的工作树索引，不允许用发行模板创建索引。
    let path = root.join(manifest::INDEX);
    Disk::worktree(root, None)?.open_file(manifest::INDEX).map_err(|e| io::Error::new(e.kind(), format!("{}：{e}", path.display())))?;
    Ok(path)
}

fn desktop_status(mut store: Store) -> io::Result<serde_json::Value> {
    if let Some(root) = crate::development_resources() {
        return Ok(serde_json::json!({
            "sources": [{
                "id": preview::WORKTREE, "key": preview::WORKTREE, "name": "本地资源工作树"
            }],
            "configuration": root.join(manifest::INDEX),
            "directory": root,
            "local": store.ledger, "localGames": game::worktree_versions(&store)?
        }));
    }
    // 只向界面交付可选择的名称与标识，文件地址和提交解析规则留在宿主。
    let catalog = Origins::load(&store)?;
    let games = game::versions(&mut store.db)?;
    Ok(serde_json::json!({
        "sources": catalog.choices()?, "configuration": catalog.path,
        "local": store.ledger, "localGames": games
    }))
}

/// 仓库目录保留系统路径字节，Git 字面引用要求 UTF-8。
fn local_git(check: bool, repo: &Path, reference: &OsStr) -> io::Result<serde_json::Value> {
    let source = GitSource::pin(repo, utf8(reference)?)?;
    let store = Store::for_user()?;
    if check {
        return Remote::inspect(&source)?.receipt(source.commit_id(), &Local::snapshot(&store)?);
    }
    publish(store, &source, source.commit_id())
}

fn check_remote(id: Option<&str>) -> io::Result<serde_json::Value> {
    // 离开此作用域会释放资源目录锁，SQLite 连接在网络查询期间不持有事务。
    let (catalog, local, db) = {
        let store = Store::for_user()?;
        if store.disk.is_worktree() {
            if id.is_some_and(|id| id != preview::WORKTREE) {
                return Err(invalid("开发桌面仅使用本地资源工作树，请重新选择来源"));
            }
            return preview::worktree(&store);
        }
        (Origins::load(&store)?, Local::snapshot(&store)?, store.into_database())
    };
    let origin = catalog.selected(id)?;
    let (source, identity) = HttpSource::for_preview(origin)?;
    let key = origin.key()?;
    // 源配置或 GitHub 身份改变时，不继续使用旧仓库的展示数据。
    let cache_key = format!("resource-preview:{key}:{identity}");
    let remote = Remote::cached(&db.entry(&cache_key)?, &source.commit, || Remote::inspect(&source))?;
    let mut result = remote.receipt(&source.commit, &local)?;
    result["origin"] = key.into();
    Ok(result)
}

fn apply_remote(sha: &OsStr, key: Option<&str>) -> io::Result<serde_json::Value> {
    // 确认和发布共用资源锁。配置换源后，
    // 即使同名也不能把旧回执交给新服务器。
    let store = Store::for_user()?;
    let catalog = Origins::load(&store)?;
    let source = HttpSource::pinned(catalog.confirmed(key)?, utf8(sha)?)?;
    publish(store, &source, &source.commit)
}

// 媒体回执使用字节流，其余操作继续使用 JSON 输出。
fn artwork_args(args: &[OsString]) -> Option<(&OsStr, &OsStr)> {
    match args {
        [action, id, role] if action == "game-art" => Some((id, role)),
        _ => None,
    }
}

/// 更新命令只接受预览使用的提交号，避免再次按会移动的分支解析。
pub fn resource_command(args: &[OsString], out: impl io::Write) -> io::Result<()> {
    if let Some((id, role)) = artwork_args(args) {
        return game::artwork(utf8(id)?, utf8(role)?, out);
    }
    let response = resource_response(args)?;
    Ok(serde_json::to_writer(out, &response)?)
}

// 版本检测、发布确认和游戏列表共享结构化错误，二进制图像单独走受限出口。
fn resource_response(args: &[OsString]) -> io::Result<serde_json::Value> {
    let (action, rest) = args.split_first().ok_or_else(usage)?;
    let action = action.to_str().ok_or_else(usage)?;
    // 拒绝所有发布入口，包括不经桌面预览就能调用的本地 Git 命令。
    if matches!(action, "apply" | "restore" | "local-git" | "check-local-git" | "restore-local-git") {
        require_installed_resources()?;
    }
    dispatch(action, rest)
}

// 只有做完工作树模式门禁，才按命令选择参数并打开对应资源。
fn dispatch(action: &str, rest: &[OsString]) -> io::Result<serde_json::Value> {
    match (action, rest) {
        ("status" | "desktop-status" | "edit-sources" | "games", []) => status(action),
        ("check", rest) => check_remote(optional_id(rest)?),
        ("restore", rest) => restore::remote(optional_id(rest)?),
        ("apply", [sha, rest @ ..]) => apply_remote(sha, optional_id(rest)?),
        (_, [repo, reference]) => git_response(action, Path::new(repo), reference),
        _ => Err(usage()),
    }
}

// 本地仓库只接受目录和引用这两个操作数，仓库目录不要求 UTF-8。
fn git_response(action: &str, repo: &Path, reference: &OsStr) -> io::Result<serde_json::Value> {
    match action {
        "restore-local-git" => restore::local(repo, utf8(reference)?),
        "local-git" | "check-local-git" => local_git(action == "check-local-git", repo, reference),
        _ => Err(usage()),
    }
}

fn usage() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("用法：\n  {}", RESOURCE_UPDATE_USAGE.join("\n  ")))
}

// 省略选择时使用配置顺序中的第一项，只有明确给定参数才解析其编码。
fn optional_id(rest: &[OsString]) -> io::Result<Option<&str>> {
    match rest {
        [] => Ok(None),
        [id] => Ok(Some(utf8(id)?)),
        _ => Err(usage()),
    }
}

// 系统路径继续保留原字节，只有配置标识必须能与 TOML 原文比较。
fn utf8(value: &OsStr) -> io::Result<&str> {
    value.to_str().ok_or_else(|| invalid("来源标识必须为 UTF-8"))
}
