//! 只读取宿主登记和已安装的版本，不隐式下载组件或执行探测脚本。
use super::{
    entry::{self, file},
    environment,
};
use crate::server::proton::{self, Kind};
use rustix::fs::Access;
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    env, io,
    path::{Path, PathBuf},
};

pub(super) fn path(value: &Value) -> &Path {
    Path::new(value.as_str().unwrap_or_default())
}

pub(super) fn program(name: &str) -> io::Result<PathBuf> {
    // 跳过空目录和相对路径。切换到游戏工作目录后工具的身份也必须保持不变。
    let paths = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&paths)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| file(&dir.join(name), Access::EXEC_OK))
        .ok_or_else(|| io::Error::other(format!("缺少运行工具：{name}")))
}

// 数字段按长度和值比较，任意长的版本号均不需要转换为机器整数。
fn version_order(mut a: &str, mut b: &str) -> Ordering {
    while !a.is_empty() && !b.is_empty() {
        let (order, rest_a, rest_b) = compare_part(a, b);
        if order != Ordering::Equal {
            return order;
        }
        (a, b) = (rest_a, rest_b);
    }
    a.len().cmp(&b.len())
}

// 数字段之前或之后的发行标记按字符比较，不按字节截断非 ASCII 文本。
fn compare_part<'a, 'b>(a: &'a str, b: &'b str) -> (Ordering, &'a str, &'b str) {
    let first = a.chars().next().expect("非空版本");
    let second = b.chars().next().expect("非空版本");
    if !first.is_ascii_digit() || !second.is_ascii_digit() {
        let order = first.to_ascii_lowercase().cmp(&second.to_ascii_lowercase());
        return (order, &a[first.len_utf8()..], &b[second.len_utf8()..]);
    }
    let (x, rest_a) = number(a);
    let (y, rest_b) = number(b);
    let order = x.len().cmp(&y.len()).then(x.cmp(y));
    (order, rest_a, rest_b)
}

// 前导零不影响数值大小，等价版本继续比较后缀。
fn number(value: &str) -> (&str, &str) {
    let size = value.bytes().take_while(u8::is_ascii_digit).count();
    let (digits, rest) = value.split_at(size);
    (digits.trim_start_matches('0'), rest)
}

// 离线登记与源码归档可在管理页展示，但不能参与启动选择。
fn candidates(rows: &Value) -> Vec<&Value> {
    let mut items: Vec<_> =
        rows.as_array().into_iter().flatten().filter(|row| row["missing"] != true && row["packageType"] != "source").collect();
    // 同版本优先受管副本，再按路径消除文件系统枚举顺序带来的差异。
    items.sort_by(|a, b| {
        version_order(b["version"].as_str().unwrap_or_default(), a["version"].as_str().unwrap_or_default())
            .then((b["managed"] == true).cmp(&(a["managed"] == true)))
            .then(path(&a["path"]).cmp(path(&b["path"])))
    });
    items
}

// 受管组件用稳定的收据 ID 绑定，外部库用绝对路径绑定。
fn pinned(item: &Value, version: &str) -> bool {
    if item["managed"] == true {
        return version.strip_prefix("local:").is_some_and(|id| item["id"] == id);
    }
    version.strip_prefix("path:").is_some_and(|name| item["path"] == name)
}

// 启动所需文件由选中的兼容组件归档协议决定。
fn usable(kind: Kind, dir: &Path) -> bool {
    kind.executable().is_some_and(|name| file(&dir.join(name), Access::EXEC_OK).is_some())
        && kind.required_files().iter().all(|name| file(&dir.join(name), Access::READ_OK).is_some())
}

fn matches_version(kind: Kind, row: &Value, version: &str) -> bool {
    if version == "default" {
        return usable(kind, path(&row["path"]));
    }
    let Some(choice) = kind.legacy_choices().get(version) else { return pinned(row, version) };
    choice.family.as_ref().is_none_or(|id| row["managed"] == true && row["familyId"] == *id)
        && choice.source.as_ref().is_none_or(|source| row["managed"] != true && row["source"] == *source)
        && choice.suffix.as_ref().is_none_or(|suffix| path(&row["path"]).ends_with(suffix))
}

fn select(kind: Kind, items: &[&Value], version: &str) -> io::Result<PathBuf> {
    // 旧版系列名必须指向唯一安装，否则交由用户确认。
    let mut found = items.iter().copied().filter(|row| matches_version(kind, row, version));
    let first = found.next();
    if kind.legacy_choices().contains_key(version) && (first.is_none() || found.next().is_some()) {
        return Err(io::Error::other(format!("无法唯一确认旧版 {} 偏好，请重新选择本机版本。", kind.label())));
    }
    Ok(first.map(|item| path(&item["path"]).to_owned()).unwrap_or_default())
}

pub(super) fn directory(dir: &Path, message: &str) -> io::Result<PathBuf> {
    entry::directory(dir).ok_or_else(|| io::Error::other(message.to_owned()))
}

// 显式自定义目录无须登记。其它模式只读本地清单，不触发联网刷新。
pub(super) fn proton_path(settings: &Value, versions: Option<&Value>) -> io::Result<PathBuf> {
    let mode = json!({"mode":environment::default_windows_mode()?});
    executable_path(environment::mode(&mode)?.component()?, settings, versions)
}

pub(super) fn executable_path(kind: Kind, settings: &Value, versions: Option<&Value>) -> io::Result<PathBuf> {
    let version = settings["version"].as_str().unwrap_or("default");
    let unavailable = format!("所选 {} 不可用，请安装或重新选择本机版本。", kind.label());
    let custom = kind.legacy_choices().get(version).is_some_and(|choice| choice.directory == Some(true));
    let selected = match (custom, versions) {
        (true, _) => path(&settings["directory"]).to_owned(),
        (_, Some(rows)) => select(kind, &candidates(rows), version)?,
        _ => select(kind, &candidates(&proton::launch_versions(kind.id())?), version)?,
    };
    let real = directory(&selected, &unavailable)?;
    // 外部登记在扫描后被链接重定向时需要重新选择。
    if version.starts_with("path:") && real != selected {
        return Err(io::Error::other(unavailable));
    }
    if !usable(kind, &real) {
        return Err(io::Error::other(format!("{} 缺少声明的可执行入口或必需文件。", kind.label())));
    }
    Ok(real)
}

pub(super) fn graphics(runtime: &Value, kind: &str) -> io::Result<Value> {
    let component =
        environment::graphics()?.components().iter().find(|item| item.id == kind).ok_or_else(|| io::Error::other("未知的兼容组件。"))?;
    let prefer = &runtime[&component.prefer];
    let version = runtime[kind]["version"].as_str().unwrap_or("auto");
    // 禁用要求撤去图形层。使用内置版本时让 Proton 自己提供 DLL。
    if version == "disabled" {
        return Ok(json!({"disabled":true}));
    }
    if version == "bundled" || (version == "auto" && prefer != true) {
        return Ok(Value::Null);
    }
    managed_graphics(kind, version, &component.label)
}

// 只允许已安装的受管图形库作为覆盖层，不能用同名外部库替代。
fn managed_graphics(kind: &str, version: &str, label: &str) -> io::Result<Value> {
    let rows = proton::launch_versions(kind)?;
    let message = format!("请为游戏安装或重新选择所需的 {label} 版本。");
    let row = candidates(&rows)
        .into_iter()
        .find(|row| version == "auto" || pinned(row, version))
        .filter(|row| row["managed"] == true)
        .ok_or_else(|| io::Error::other(message.clone()))?;
    Ok(json!({"path":directory(path(&row["path"]),&message)?,"version":row["version"]}))
}

fn readable(path: &Path, message: &'static str) -> io::Result<PathBuf> {
    file(path, Access::READ_OK).ok_or_else(|| io::Error::other(message))
}

// 在启动脚本执行前固定所有工具和用户选择的文件。此处不修改前缀。
pub(super) fn prepare(runtime: &Value, prefix: &Path, files: &mut Value) -> io::Result<Value> {
    let proton = &runtime["proton"];
    if !super::config::select_option("proton.windows", &proton["windows"])? {
        return Err(io::Error::other("请选择有效的 Windows 版本。"));
    }
    // Windows 版本将参与写入注册表，只使用表单声明中的选项。
    let mode = environment::mode(runtime)?;
    let kind = mode.component()?;
    let executable = kind.executable().ok_or_else(|| io::Error::other("运行环境缺少可执行入口"))?;
    let mut result = json!({"windows":proton["windows"],"wrapperCommands":environment::launch_wrappers()?.command(runtime)?,"executable":executable,"component":kind.id()});
    // 关闭容器时直接运行兼容层，本机可以没有 umu-run。
    if proton["pressureVessel"] != false {
        result["umu"] = json!(program(mode.launcher()?)?);
    }
    files["proton"] = json!(executable_path(kind, proton, None)?);
    files["prefix"] = json!(directory(prefix, "游戏的 Wine Prefix 不可用。")?);
    prepare_graphics(files, runtime)?;
    // 只在选择了注册表文件时要求该文件可读。
    let registry = path(&proton["registryFile"]);
    if !registry.as_os_str().is_empty() {
        result["registry"] = json!(readable(registry, "游戏注册表文件不可读。")?);
    }
    Ok(result)
}

fn prepare_graphics(files: &mut Value, runtime: &Value) -> io::Result<()> {
    // 不读取未参与组件的离线配置。停用时必须恢复原件的组件仍要进入暂存计划。
    files["graphics"] = json!({});
    for component in environment::graphics()?.components().iter().filter(|item| item.stage(runtime)) {
        files["graphics"][&component.id] = graphics(runtime, &component.id)?;
        if let Some([name, slot]) = &component.file {
            let config = path(&runtime[&component.id][name]);
            if !config.as_os_str().is_empty() {
                let message = format!("{} 配置文件不可读。", component.label);
                files[slot] = json!(file(config, Access::READ_OK).ok_or_else(|| io::Error::other(message))?);
            }
        }
    }
    Ok(())
}

// 游戏看到的是包装器的虚拟屏幕，未指定时才采用宿主显示器。
pub(super) fn resolution(config: &Value, display: Option<&String>) -> io::Result<Value> {
    Ok(environment::launch_wrappers()?.resolution(config, display))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_selection_uses_receipts_and_preserves_explicit_choices() -> io::Result<()> {
        // 数字序与字符串序不同，同版的受管和外部路径都应能选中。
        let rows = json!([
            {"version":"v9","managed":true,"path":"/old","familyId":"ge-proton"},
            {"version":"v10","path":"/external"},
            {"version":"v10","managed":true,"path":"/managed","id":"receipt","familyId":"ge-proton"},
            {"version":"v30","packageType":"source"},
            {"version":"v90","missing":true},
        ]);
        let kind = Kind::resolve("proton")?;
        let items = candidates(&rows);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["path"], "/managed");
        assert_eq!(select(kind, &items, "local:receipt")?, Path::new("/managed"));
        assert_eq!(select(kind, &items, "path:/external")?, Path::new("/external"));
        // 没有收据的同名路径不能覆盖原有的固定选择。
        assert!(select(kind, &items, "path:/managed")?.as_os_str().is_empty());
        assert!(select(kind, &items, "ge").is_err());
        Ok(())
    }
}
