//! 只有持有前缀租约的实际会话才创建私有 Proton，退出或失败时由宿主收回。
use super::{Layer, path};
use rustix::fs::ioctl_ficlone;
use serde_json::{Value, json};
use std::{
    fs::{self, File, Permissions},
    io,
    os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink},
    path::Path,
};
use tempfile::{Builder, TempDir};

fn duplicate(source: &Path, target: &Path) -> io::Result<()> {
    let mut input = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(source)?;
    let meta = input.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("Proton 组件必须是普通文件。"));
    }
    // 保留启动脚本执行位，支持时采用写时复制，跨文件系统回退到流式复制。
    let mut output = File::options().write(true).create_new(true).mode(meta.permissions().mode() & 0o777).open(target)?;
    if ioctl_ficlone(&output, &input).is_err() {
        io::copy(&mut input, &mut output)?;
    }
    Ok(())
}

fn copy_tool(source: &Path, target: &Path) -> io::Result<()> {
    fs::create_dir(target)?;
    for item in fs::read_dir(source)? {
        let item = item?;
        copy_entry(&item, &target.join(item.file_name()))?;
    }
    Ok(())
}

fn copy_entry(item: &fs::DirEntry, dest: &Path) -> io::Result<()> {
    let kind = item.file_type()?;
    // 原样保留链接文本，绝不沿链接递归复制用户磁盘或前缀。
    if kind.is_symlink() {
        return symlink(fs::read_link(item.path())?, dest);
    }
    if kind.is_dir() {
        return copy_tool(&item.path(), dest);
    }
    if !kind.is_file() {
        return Err(io::Error::other("Proton 目录包含特殊文件。"));
    }
    duplicate(&item.path(), dest)
}

pub(in crate::server::game_launch::runtime) fn prepare(plan: &mut Value) -> io::Result<Option<TempDir>> {
    let files = &plan["files"];
    let mut layers = Vec::new();
    // 未登记的标识不能静默跳过或匹配另一套组件。
    for (kind, selection) in files["graphics"].as_object().into_iter().flatten() {
        if !selection.is_null() {
            layers.push((Layer::parse(kind)?, selection));
        }
    }
    // 内置层、原生游戏和 WineD3D 跳过整树复制。
    if layers.is_empty() {
        return Ok(None);
    }
    let original = path(&files["proton"]);
    let prefix = path(&files["prefix"]);
    // 两条路径已在准备启动计划时解析成绝对规范路径。
    if prefix.starts_with(original) {
        return Err(io::Error::other("前缀目录须位于 Proton 安装目录之外。"));
    }
    // 目录所有权随会话释放，任一复制步骤失败也不会遗留已修改的工具树。
    let owner = Builder::new().prefix(".ssmt4-proton-").permissions(Permissions::from_mode(0o700)).tempdir_in(prefix)?;
    let staged = owner.path().join("tool");
    copy_tool(original, &staged)?;
    for (layer, selection) in layers {
        let copies = layer.replacements(&staged, selection)?;
        for copy in copies {
            // 只移除独占副本里的目录项，避免写入 DLL 链接实际指向的共享文件。
            fs::remove_file(&copy.target)?;
            duplicate(&copy.source, &copy.target)?;
        }
    }
    // 诊断保留原工具名，注册表、游戏和后置脚本共享同一个临时路径。
    bind(plan, &staged)?;
    Ok(Some(owner))
}

// UMU 根据环境寻找 Proton。直启路径还要同步更新注册表命令和包装器后的实际程序。
fn bind(plan: &mut Value, tool: &Path) -> io::Result<()> {
    if plan["proton"]["umu"].is_null() {
        let index = plan["runtimeIndex"].as_u64().ok_or_else(|| io::Error::other("启动计划缺少兼容层入口。"))? as usize;
        let entry = plan["proton"]["executable"].as_str().ok_or_else(|| io::Error::other("图形暂存计划缺少运行入口"))?;
        let executable = json!(tool.join(entry));
        plan["command"][index] = executable.clone();
        plan["proton"]["entry"][0] = executable;
    }
    plan["env"][super::super::environment::authority()?.tool()] = json!(tool);
    Ok(())
}
