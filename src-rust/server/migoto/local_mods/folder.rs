//! 已安装任务下的文件夹操作。打开目录使用清单身份，导入则使用已确认的选择器路径和档案偏好。
//! 打开缺失的活动根和导入会写入，条目选择始终读取原有双根清单。

use super::{Copy, ModWorkspace, Receipt, Roots, invalid, mod_files, read_request, scan, workspace};
use crate::server::{
    filesystem::{descriptor, open_existing},
    game_install::guard,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(super) fn import((task, api): (&File, ModWorkspace), source: &Path, preference: impl Fn() -> io::Result<bool>) -> io::Result<Roots> {
    // 文件选择器可能打开很久。读取已握手的档案才允许准备目录，页面不提供启用值。
    let enabled = preference()?;
    let roots = Roots::resolve(task, api, true)?;
    let name = source.file_name().and_then(OsStr::to_str).ok_or_else(|| invalid("Mod 文件夹名称无效。"))?;
    let (source, target) = (open_existing(source)?, roots.required(usize::from(!enabled))?);
    // 不能把暂存目标放在导入源里面，否则复制会遍历自己的输出。
    if fs::read_link(descriptor(target))?.starts_with(fs::read_link(descriptor(&source))?) {
        return Err(invalid("请选择单个 Mod 文件夹，而不是其存储目录。"));
    }
    // 大文件复制期间档案可能关闭或偏好改变。在发布边界重新核对，失败时暂存包由所有者清理。
    let confirm = || {
        if preference()? != enabled {
            return Err(invalid("Mod 导入偏好已更改，请重新导入。"));
        }
        Ok(())
    };
    Receipt::local(name).publish((target, enabled), |stage| mod_files::copy_package(&source, stage), confirm)?;
    Ok(roots)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderRequest {
    game: String,
    task: String,
    workspace: ModWorkspace,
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
    let FolderRequest { game, task, workspace: api, id } = read_request(input)?;
    let path = resolve_folder((&game, &task), api, id.as_deref())?;
    serde_json::to_writer(out, &FolderReply { path }).map_err(io::Error::from)
}

fn resolve_folder(target: (&str, &str), api: ModWorkspace, id: Option<&str>) -> io::Result<PathBuf> {
    let task = workspace(target, api)?;
    let roots = Roots::resolve(&task, api, false)?;
    if id.is_some() || roots.active.is_some() {
        return folder_path(&task, &roots, id);
    }
    // 仅在缺失活动目录时获取写租约；拿锁后重新核对安装代次和所选工作区。
    let _lease = guard::game(target.0)?;
    let task = workspace(target, api)?;
    let roots = Roots::resolve(&task, api, true)?;
    folder_path(&task, &roots, None)
}

fn folder_path(task: &File, roots: &Roots, id: Option<&str>) -> io::Result<PathBuf> {
    let task_path = fs::read_link(descriptor(task))?;
    // 指定包时只能从本轮清单取目录，过期的选择不能退回到工作区根。
    let copy = id.map(|id| scanned_copy(roots, id)).transpose()?;
    // 未指定包时打开启用目录。禁用包则保留其实际的 .Mods 路径及后缀。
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
        fixture(root, &format!("Mod/DX11/Mods/attachment-a/{RECEIPT}"), r#"{"id":"attachment-a","name":"同名"}"#)?;
        fixture(root, &format!("Mod/DX11/Mods/.Mods/attachment-b.disable/{RECEIPT}"), r#"{"id":"attachment-b","name":"同名"}"#)?;
        let task = File::open(root)?;
        let roots = Roots::resolve(&task, ModWorkspace::Dx11, false)?;
        for (id, path) in
            [("package:attachment-a", "Mod/DX11/Mods/attachment-a"), ("package:attachment-b", "Mod/DX11/Mods/.Mods/attachment-b.disable")]
        {
            assert_eq!(folder_path(&task, &roots, Some(id))?, root.join(path));
        }
        // 显示名称和相对路径不是清单身份，即使磁盘上有对应目录也不能替代 ID。
        for id in ["同名", "../Mod/DX11/Mods/attachment-a", "Mod/DX11/Mods/attachment-a", "package:missing"] {
            assert!(folder_path(&task, &roots, Some(id)).is_err());
        }
        Ok(())
    }

    #[test]
    fn mod_folder_opens_the_loose_ini_parent_without_migrating_legacy() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fixture(root, "Mod/DX11/Mods/loose.ini", MOD_INI)?;
        fixture(root, ".Mod/loose.ini", MOD_INI)?;
        fixture(root, "Mod/DX11/Mods/settings.ini", "[General]\ncolor = 4")?;
        let task = File::open(root)?;
        let roots = Roots::resolve(&task, ModWorkspace::Dx11, false)?;
        // 散装 INI 始终打开启用目录，忽略工作区之外的文件。
        assert_eq!(folder_path(&task, &roots, None)?, root.join("Mod/DX11/Mods"));
        assert_eq!(folder_path(&task, &roots, Some("ini:true:loose.ini"))?, root.join("Mod/DX11/Mods"));
        assert!(folder_path(&task, &roots, Some("ini:false:loose.ini")).is_err());
        assert!(folder_path(&task, &roots, Some("ini:true:settings.ini")).is_err());
        assert!(!root.join("Mod/.config").exists());
        Ok(())
    }

    #[test]
    fn mod_folder_prepares_and_checks_the_selected_root() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let task = File::open(root.path())?;
        let roots = Roots::resolve(&task, ModWorkspace::Dx11, true)?;
        assert_eq!(folder_path(&task, &roots, None)?, root.path().join("Mod/DX11/Mods"));
        let hidden = root.path().join("Mod/DX11/Mods/.Mods");
        fs::rename(&hidden, root.path().join("moved"))?;
        symlink("..", hidden)?;
        // 既有禁用根即使本次不打开，也不能绕过双根校验。
        assert!(Roots::resolve(&task, ModWorkspace::Dx11, false).is_err());
        Ok(())
    }

    #[test]
    fn mod_folder_rejects_links_and_replacements_at_the_scanned_path() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fixture(root, "Mod/DX11/Mods/model/a.ini", MOD_INI)?;
        let task = File::open(root)?;
        let roots = Roots::resolve(&task, ModWorkspace::Dx11, false)?;
        let path = root.join("Mod/DX11/Mods/model");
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
        fixture(root, "Mod/DX11/Mods/model/a.ini", MOD_INI)?;
        assert!(verified_folder(path, &held).is_err());
        Ok(())
    }

    #[test]
    fn mod_folder_request_rejects_client_paths() -> io::Result<()> {
        let root: FolderRequest = read_request(r#"{"game":"one","task":"42","workspace":"dx11"}"#.as_bytes())?;
        assert!(root.id.is_none());
        // 不接受与扫描 ID 并列的替代路径，也不把显式空值变成根请求。
        for injected in [
            r#"{"game":"one","task":"42","workspace":"dx11","id":"package:real","path":"/tmp"}"#,
            r#"{"game":"one","task":"42","workspace":"dx11","id":null}"#,
        ] {
            assert!(read_request::<FolderRequest>(injected.as_bytes()).is_err());
        }
        Ok(())
    }
}
