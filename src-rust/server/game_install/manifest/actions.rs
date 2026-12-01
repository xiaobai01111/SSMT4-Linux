//! 介质表与产物入口是两个名称空间。只有清单显式标为安装器时才要求执行。

use super::{ArchiveFormat, Asset, Install, Plan, invalid, paths::validate_path, validate::hex};
use std::{collections::HashSet, io};

fn setup_path(s: &str) -> io::Result<()> {
    validate_path(s)?;
    // 扩展名只是动作声明的早期筛选，实际执行前还会核验 PE 结构。
    if s.rsplit_once('.').is_none_or(|(_, ext)| !ext.eq_ignore_ascii_case("exe")) {
        return Err(invalid("声明的安装器不是 EXE"));
    }
    Ok(())
}

fn volume_format(format: ArchiveFormat, part: &str) -> io::Result<()> {
    let ext = part.rsplit_once('.').map(|(_, e)| e.as_bytes()).unwrap_or_default();
    let numbered_zip =
        matches!(ext, [b'z'|b'Z', a, b, rest @ ..] if a.is_ascii_digit() && b.is_ascii_digit() && rest.iter().all(u8::is_ascii_digit));
    // 原生 ZIP 多磁盘的偏移语义不同，不能假装为普通 ZIP 的连续字节切片。
    if format == ArchiveFormat::Zip && numbered_zip {
        return Err(invalid(format!("不支持原生多磁盘 ZIP：{part}")));
    }
    Ok(())
}

fn volumes(assets: &[Asset], format: ArchiveFormat, parts: &[String]) -> io::Result<()> {
    let mut remaining: HashSet<_> = assets.iter().map(|a| a.path.as_str()).collect();
    if parts.is_empty() || parts.len() != remaining.len() {
        return Err(invalid("归档卷表和资源成员数量不符"));
    }
    if format == ArchiveFormat::Tar && parts.len() != 1 {
        return Err(invalid("不支持分卷 tar"));
    }
    // 按上游显式顺序授权每一卷；不从目录中自动寻找相似前缀的文件。
    for part in parts {
        let listed_once = remaining.remove(part.as_str());
        if !listed_once {
            return Err(invalid(format!("未知或重复的归档卷：{part}")));
        }
        volume_format(format, part)?;
    }
    // 数量相等且逐个唯一认领，任何未引用成员也会使卷表失败。
    Ok(())
}

fn archive_setup(setup: Option<&str>, sha: Option<&str>) -> io::Result<()> {
    // 解出的 EXE 只有被明确点名且有最终产物证明时，才会交给交互分支。
    match (setup, sha) {
        (None, None) => Ok(()),
        (Some(path), Some(digest)) if hex(digest, 64) => setup_path(path),
        _ => Err(invalid("归档向导必须同时指定 setup 和产物 entrySha256")),
    }
}

fn archive_action(
    assets: &[Asset],
    (format, parts, root): (ArchiveFormat, &[String], &str),
    wizard: (Option<&str>, Option<&str>),
) -> io::Result<()> {
    // 包装目录和可执行向导的路径各自验证，不能相互充当身份凭据。
    if root != "." {
        validate_path(root)?;
    }
    volumes(assets, format, parts)?;
    archive_setup(wizard.0, wizard.1)
}

impl Plan {
    // 相对入口必须精确匹配，不能扫描目录后选择“名字看起来合适”的 EXE。
    fn require_asset(&self, path: &str) -> io::Result<()> {
        if self.assets.iter().any(|a| a.path == path) {
            return Ok(());
        }
        Err(invalid(format!("文件树缺少声明的入口或安装器：{path}")))
    }

    fn check_installer(&self, setup: &str, digest: &str) -> io::Result<()> {
        setup_path(setup)?;
        if !hex(digest, 64) {
            return Err(invalid("缺少安装产物 SHA-256"));
        }
        if let Some(path) = self.install.prefix_entry() {
            super::super::prefix_launcher::validate_exe(path)?;
            if self.prefix_launcher.is_some() {
                return Err(invalid("已声明安装产物入口，不能再以独立前置启动器覆盖"));
            }
        }
        self.require_asset(setup)
    }

    pub(super) fn check_action(&self) -> io::Result<()> {
        // 直接文件引用产物入口；其他模式只允许其专属的冻结元数据参与部署。
        match &self.install {
            Install::Files {} => self.require_asset(&self.entry),
            Install::Sophon { .. } => Err(invalid("Sophon 索引必须展开后才能冻结")),
            Install::Blocks { files, unpacked_bytes } => super::blocks::validate(self, files, *unpacked_bytes),
            Install::PatcherPak { packs, unpacked_bytes } => super::patcher_pak::validate(self, packs, *unpacked_bytes),
            Install::Installer { setup, entry_sha256, .. } => self.check_installer(setup, entry_sha256),
            Install::Archive { format, parts, root, setup, entry_sha256, .. } => {
                archive_action(&self.assets, (*format, parts, root), (setup.as_deref(), entry_sha256.as_deref()))
            }
        }
    }
}
