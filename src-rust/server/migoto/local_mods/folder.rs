//! 将已安装任务和本地清单身份转换成文件管理器可打开的目录。
//! 只有打开缺失的活动根需要写入；条目选择始终读取原有双根清单。

use super::{ACTIVE, Copy, Roots, invalid, read_request, scan, workspace};
use crate::server::{
    filesystem::{descriptor, open_existing},
    game_install::guard,
    task_cache,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::PathBuf,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderRequest {
    game: String,
    task: String,
    #[serde(default, deserialize_with = "present_folder_id")]
    id: Option<String>,
}

fn present_folder_id<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Option<String>, D::Error> {
    // 只有省略 ID 才是根按钮；显式 null 不能把条目请求变成创建目录。
    String::deserialize(decoder).map(Some)
}

#[derive(Serialize)]
struct FolderReply {
    path: PathBuf,
}

pub(in crate::server::migoto) fn run(input: impl Read, out: impl Write) -> io::Result<()> {
    let FolderRequest { game, task, id } = read_request(input)?;
    let path = resolve_folder((&game, &task), id.as_deref())?;
    serde_json::to_writer(out, &FolderReply { path }).map_err(io::Error::from)
}

fn resolve_folder(target: (&str, &str), id: Option<&str>) -> io::Result<PathBuf> {
    let task = workspace(target)?;
    let roots = Roots::resolve(&task, false)?;
    if id.is_some() || roots.active.is_some() {
        return folder_path(&task, &roots, id);
    }
    // 仅在缺失活动目录时获取写租约；拿锁后重新核对安装代次和两种根名。
    let _lease = guard::game(target.0)?;
    let task = workspace(target)?;
    let mut roots = Roots::resolve(&task, false)?;
    create_active_root(&task, &mut roots)?;
    folder_path(&task, &roots, None)
}

fn create_active_root(task: &File, roots: &mut Roots) -> io::Result<()> {
    // 浏览不迁移旧根，也不为打开文件夹创建无关的禁用目录。
    if roots.active.is_none() {
        roots.active = Some(task_cache::child(task, ACTIVE.as_ref())?);
    }
    Ok(())
}

fn folder_path(task: &File, roots: &Roots, id: Option<&str>) -> io::Result<PathBuf> {
    let task_path = fs::read_link(descriptor(task))?;
    let copy = id.map(|id| scanned_copy(roots, id)).transpose()?;
    let index = copy.as_ref().map_or(0, |copy| copy.root);
    let path = task_path.join(roots.ordered()[index].0);
    // 散装 INI 只打开扫描所在根；它本身不是文件管理器的目录目标。
    match &copy {
        Some(Copy { leaf, directory: Some(directory), .. }) => verified_folder(path.join(leaf), directory),
        _ => verified_folder(path, roots.required(index)?),
    }
}

fn scanned_copy(roots: &Roots, id: &str) -> io::Result<Copy> {
    // 同一收据有两份时，首份与清单展示的启用状态和相对路径一致。
    let package = scan(roots)?.remove(id);
    package.and_then(|package| package.copies.into_iter().next()).ok_or_else(|| invalid("Mod 清单已变化，请刷新后重试。"))
}

fn verified_folder(path: PathBuf, held: &File) -> io::Result<PathBuf> {
    // 系统文件管理器只接收路径；交付前不跟随链接，并确认路径仍是扫描到的目录。
    let current = open_existing(&path)?.metadata()?;
    let original = held.metadata()?;
    if (current.dev(), current.ino()) != (original.dev(), original.ino()) {
        return Err(invalid("Mod 目录已移动或替换，请刷新后重试。"));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::super::{
        RECEIPT, direct_id,
        tests::{MOD_INI, fixture},
    };
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn mod_folder_distinguishes_attachments_with_the_same_display_name() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        // 两个站点附件显示同名，ID 和磁盘条目不同；禁用副本不能被启用副本抢占。
        fixture(root, &format!("Mod/attachment-a/{RECEIPT}"), r#"{"id":"attachment-a","name":"同名"}"#)?;
        fixture(root, &format!(".Mod/attachment-b/{RECEIPT}"), r#"{"id":"attachment-b","name":"同名"}"#)?;
        let task = File::open(root)?;
        let roots = Roots::resolve(&task, false)?;
        for (id, path) in [("package:attachment-a", "Mod/attachment-a"), ("package:attachment-b", ".Mod/attachment-b")] {
            assert_eq!(folder_path(&task, &roots, Some(id))?, root.join(path));
        }
        // 显示名称和相对路径不是清单身份，即使磁盘上有对应目录也不能替代 ID。
        for id in ["同名", "../Mod/attachment-a", "Mod/attachment-a", "package:missing"] {
            assert!(folder_path(&task, &roots, Some(id)).is_err());
        }
        Ok(())
    }

    #[test]
    fn mod_folder_opens_the_loose_ini_parent_without_migrating_legacy() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fixture(root, "Mods/loose.ini", MOD_INI)?;
        fixture(root, ".Mod/loose.ini", MOD_INI)?;
        fixture(root, "Mods/settings.ini", "[General]\ncolor = 4")?;
        let task = File::open(root)?;
        let roots = Roots::resolve(&task, false)?;
        // 根按钮沿用旧根，两个同名散装 INI 也只能各自打开其扫描所在目录。
        assert_eq!(folder_path(&task, &roots, None)?, root.join("Mods"));
        assert_eq!(folder_path(&task, &roots, Some("ini:true:loose.ini"))?, root.join("Mods"));
        assert_eq!(folder_path(&task, &roots, Some("ini:false:loose.ini"))?, root.join(".Mod"));
        assert!(folder_path(&task, &roots, Some("ini:true:settings.ini")).is_err());
        assert!(!root.join("Mod").exists());
        Ok(())
    }

    #[test]
    fn mod_folder_creates_only_the_active_root() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let task = File::open(root.path())?;
        let mut roots = Roots::resolve(&task, false)?;
        // 缺少工作区时仅准备根按钮要打开的 Mod，不触碰禁用根。
        create_active_root(&task, &mut roots)?;
        assert_eq!(folder_path(&task, &roots, None)?, root.path().join("Mod"));
        assert!(!root.path().join(".Mod").exists());
        symlink("..", root.path().join(".Mod"))?;
        // 既有禁用根即使本次不打开，也不能绕过双根校验。
        assert!(Roots::resolve(&task, false).is_err());
        Ok(())
    }

    #[test]
    fn mod_folder_rejects_links_and_replacements_at_the_scanned_path() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fixture(root, "Mod/model/a.ini", MOD_INI)?;
        let task = File::open(root)?;
        let roots = Roots::resolve(&task, false)?;
        let path = root.join("Mod/model");
        let held = File::open(&path)?;
        let id = direct_id("model", Some(&held), true)?;
        // 换址后的项不能继承旧选择，交付文件管理器前也不能复用原路径。
        let outside = tempfile::tempdir()?;
        let moved = outside.path().join("model");
        let renamed = fs::rename(&path, &moved);
        renamed.map_err(|error| io::Error::new(error.kind(), format!("移出测试 Mod：{error}")))?;
        symlink(&moved, &path)?;
        assert!(folder_path(&task, &roots, Some(&id)).is_err());
        assert!(verified_folder(path.clone(), &held).is_err());
        fs::remove_file(&path)?;
        // 同名真实目录也要验证句柄身份，光拒绝链接还不够。
        fixture(root, "Mod/model/a.ini", MOD_INI)?;
        assert!(verified_folder(path, &held).is_err());
        Ok(())
    }

    #[test]
    fn mod_folder_request_rejects_client_paths() -> io::Result<()> {
        let root: FolderRequest = read_request(r#"{"game":"one","task":"42"}"#.as_bytes())?;
        assert!(root.id.is_none());
        // 不接受与扫描 ID 并列的替代路径，也不把显式空值变成根请求。
        for injected in [r#"{"game":"one","task":"42","id":"package:real","path":"/tmp"}"#, r#"{"game":"one","task":"42","id":null}"#] {
            assert!(read_request::<FolderRequest>(injected.as_bytes()).is_err());
        }
        Ok(())
    }
}
