//! 路径查询、预览、预检和实际执行共用同一登记投影，不根据游戏名或渠道猜测入口。
use super::{RuntimeMode, options::Launch, prefix_launcher::PrefixLauncher};
use crate::server::game_install::{manifest, prefix_launcher};
use rustix::fs::{Access, AtFlags, CWD, accessat};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

// 只消费安装服务的投影，不从玩家的启动草稿推导登记根目录或发行方渠道。
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Target {
    game_dir: PathBuf,
    entry: String,
    prefix: PathBuf,
    import_root: Option<PathBuf>,
    imported: bool,
    prefix_launcher: Option<PrefixLauncher>,
    publisher_exact: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Files {
    pub executable: PathBuf,
    pub cwd: PathBuf,
    pub entry_in_prefix: bool,
}

fn invalid() -> io::Error {
    io::Error::other("请安装游戏或指定有效的主程序。")
}

fn launcher_error() -> io::Error {
    io::Error::other("游戏资源中的 Prefix 启动器配置无效。")
}

pub(super) fn file(path: &Path, access: Access) -> Option<PathBuf> {
    // 不打开可能被替换成管道的文件；只核对规范路径、类型和当前有效身份的权限。
    if !path.is_absolute() {
        return None;
    }
    let real = path.canonicalize().ok()?;
    if !fs::metadata(&real).ok()?.is_file() {
        return None;
    }
    accessat(CWD, &real, access, AtFlags::EACCESS).ok()?;
    Some(real)
}

pub(super) fn directory(path: &Path) -> Option<PathBuf> {
    path.is_absolute().then(|| path.canonicalize().ok()).flatten().filter(|dir| dir.is_dir())
}

pub(super) fn resolve(target: &Value, launch: &Launch, (mode, locked): (RuntimeMode, Option<&Path>)) -> io::Result<Files> {
    let target = Target::from_registration(target)?;
    let entry = target.entry.strip_prefix("C:/");
    if mode == RuntimeMode::Invalid {
        return Err(io::Error::other("已保存的游戏配置无效，请重新保存。"));
    }
    // C 盘内登记的主程序优先于发行方启动器，二者都不能按普通相对路径处理。
    let executable = if let Some(entry) = entry {
        managed_prefix(&target.prefix, entry)?
    } else if let Some(launcher) = &target.prefix_launcher {
        target.publisher(launcher, launch, (mode, locked))?
    } else {
        target.direct(&launch.executable, mode)?
    };
    // 工作目录默认绑定最终入口。发行方启动器的游戏数据目录另由登记提供。
    let path = if launch.cwd.as_os_str().is_empty() { executable.parent().ok_or_else(invalid)? } else { &launch.cwd };
    let cwd = directory(path).ok_or_else(|| io::Error::other("游戏工作目录不可用。"))?;
    Ok(Files { executable, cwd, entry_in_prefix: entry.is_some() })
}

// 同时确定两个脚本是否可执行，不能等退出游戏后才报告后置脚本无效。
pub(super) fn scripts(launch: &Launch) -> io::Result<Value> {
    let script = |path: &Path, label: &str| {
        if path.as_os_str().is_empty() {
            return Ok(None);
        }
        file(path, Access::EXEC_OK).map(Some).ok_or_else(|| io::Error::other(format!("游戏启动{label}脚本不可执行。")))
    };
    Ok(serde_json::json!({"pre":script(&launch.pre_script,"前")?,"post":script(&launch.post_script,"后")?}))
}

fn managed_prefix(prefix: &Path, entry: &str) -> io::Result<PathBuf> {
    // 受管 C: 回执不接受草稿覆盖，也不沿链接跳往其他前缀。
    let unavailable = || io::Error::other("受管 Wine Prefix 内的游戏入口不可用。");
    prefix_launcher::validate_exe(entry).map_err(|_| unavailable())?;
    let declared = prefix.join("drive_c").join(entry);
    file(&declared, Access::READ_OK).filter(|real| *real == declared).ok_or_else(unavailable)
}

impl Target {
    // 仅配置了绝对主程序的游戏可以没有安装任务。
    fn from_registration(target: &Value) -> io::Result<Self> {
        if target.is_null() {
            return Ok(Self::default());
        }
        Self::deserialize(target).map_err(|_| launcher_error())
    }

    // 用户显式提供的绝对路径可以在安装目录之外。
    fn selected(&self, custom: &Path) -> io::Result<PathBuf> {
        if custom.as_os_str().is_empty() {
            manifest::validate_import_path(&self.entry).map_err(|_| invalid())?;
            return Ok(self.game_dir.join(&self.entry));
        }
        if custom.is_absolute() {
            return Ok(custom.to_owned());
        }
        // 导入路径基准来自原登记，切换工作目录不能改变它。
        manifest::validate_import_path(custom.to_str().ok_or_else(invalid)?)?;
        Ok(self.import_root.as_ref().unwrap_or(&self.game_dir).join(custom))
    }

    fn direct(&self, custom: &Path, mode: RuntimeMode) -> io::Result<PathBuf> {
        let automatic = custom.as_os_str().is_empty();
        let selected = self.selected(custom)?;
        // Windows 程序由兼容层读取，只有原生入口才需要 Unix 执行位。
        let access = if mode == RuntimeMode::Native { Access::EXEC_OK } else { Access::READ_OK };
        let real = file(&selected, access).ok_or_else(invalid)?;
        if !automatic && custom.is_relative() && real != selected {
            return Err(io::Error::other("相对主程序路径不能经过符号链接。"));
        }
        // 自动入口必须仍指向导入时登记的文件，不能随目录链接重定向。
        if automatic && let Some(root) = &self.import_root {
            if real != root.join(&self.entry) {
                return Err(io::Error::other("导入的游戏入口已变化，请检查原游戏目录。"));
            }
            if mode == RuntimeMode::Proton && manifest::validate_import_entry(&self.entry).is_err() {
                return Err(io::Error::other("请切回 Linux 原生模式或更正 .exe 入口。"));
            }
        }
        Ok(real)
    }

    fn publisher(&self, launcher: &PrefixLauncher, launch: &Launch, (mode, locked): (RuntimeMode, Option<&Path>)) -> io::Result<PathBuf> {
        launcher.validate().map_err(|_| launcher_error())?;
        let PrefixLauncher { name, path } = launcher;
        if mode != RuntimeMode::Proton {
            return Err(io::Error::other(format!("启动“{name}”需要 Proton 运行环境。")));
        }
        // 同名游戏本体不能充当发行方启动器，手动选择与自动查找遵循相同约束。
        let game = self.game_dir.join(&self.entry).canonicalize().ok();
        let filename = path.rsplit('/').next().ok_or_else(launcher_error)?;
        let installed = |candidate: &Path| installed_launcher(candidate, filename, game.as_deref());
        if !launch.executable.as_os_str().is_empty() {
            return installed(&launch.executable).ok_or_else(|| {
                io::Error::other(format!("请选择“{name}”已安装的 {filename}，或清空主程序使用默认位置；不要选择安装包或游戏本体。"))
            });
        }
        // 真正启动时优先使用租约内的路径，预览才能使用尚未锁定的草稿。
        let prefix = self.publisher_prefix(launch, locked)?;
        find_launcher(prefix, (path, self.publisher_exact), installed).ok_or_else(|| self.missing_launcher(name, prefix))
    }

    fn publisher_prefix<'a>(&'a self, launch: &'a Launch, locked: Option<&'a Path>) -> io::Result<&'a Path> {
        let custom = (!launch.prefix.as_os_str().is_empty()).then_some(launch.prefix.as_path());
        let prefix = locked.or(custom).unwrap_or(&self.prefix);
        if !prefix.is_absolute() {
            return Err(io::Error::other("游戏的 Wine Prefix 不可用。"));
        }
        Ok(prefix)
    }

    fn missing_launcher(&self, name: &str, prefix: &Path) -> io::Error {
        // 外部导入没有托管安装任务，不引导用户执行不可用的下载操作。
        let hint = if self.imported {
            "请按发行方说明将启动器安装到此游戏的 Proton Prefix"
        } else {
            "请在应用的游戏设置中下载启动器，并安装到游戏的 Proton Prefix"
        };
        io::Error::other(format!("未找到“{name}”。{hint}：{}", prefix.display()))
    }
}

fn installed_launcher(path: &Path, name: &str, game: Option<&Path>) -> Option<PathBuf> {
    // 手选链接的两端均需与已登记的文件名相符。
    let matches = |p: &Path| p.file_name().and_then(|s| s.to_str()).is_some_and(|s| s.to_lowercase() == name.to_lowercase());
    let real = file(path, Access::READ_OK)?;
    (matches(path) && matches(&real) && Some(real.as_path()) != game).then_some(real)
}

fn find_launcher(prefix: &Path, (path, exact): (&str, bool), installed: impl Fn(&Path) -> Option<PathBuf>) -> Option<PathBuf> {
    let root = directory(prefix)?;
    // 兼容两种 Wine 布局。官方修复操作必须使用声明的原路径。
    ["drive_c", "pfx/drive_c"].into_iter().find_map(|layout| {
        let declared = root.join(layout);
        let drive = directory(&declared)?;
        if drive == root || !drive.starts_with(&root) || (exact && drive != declared) {
            return None;
        }
        // 核对解析后的文件仍在相同的盘内，避免借助嵌套目录链接离开前缀。
        let expected = drive.join(path);
        installed(&expected).filter(|file| file.starts_with(&drive) && (!exact || *file == expected))
    })
}
