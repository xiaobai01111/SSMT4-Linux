//! 图形层的参数展开、预检和部署共用相同的 Proton 布局及架构判定。
mod layout;
mod stage;
#[cfg(test)]
mod tests;

use super::{entry, environment, tools::path};
use layout::Arch;
pub(super) use layout::{Layout, Libraries};
use rustix::fs::Access;
use serde_json::{Value, json};
pub(super) use stage::prepare;
use std::{
    fs::{self, File},
    io,
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

// 同一次启动的环境快照同时提供组件身份、恢复规则和两种架构的查找路径。
struct Layer<'a> {
    layout: &'a Layout,
    libraries: &'a Libraries,
    label: &'a str,
}

fn readable(file: &Path) -> bool {
    entry::file(file, Access::READ_OK).is_some()
}

impl Layer<'_> {
    fn parse(kind: &str) -> io::Result<Layer<'static>> {
        let policy = environment::graphics()?;
        let component = policy.components().iter().find(|item| item.id == kind).ok_or_else(|| io::Error::other("未知的兼容组件。"))?;
        Ok(Layer { layout: &policy.layout, libraries: &component.libraries, label: &component.label })
    }

    fn bundled(&self, proton: &Path, arch: &Arch) -> Option<PathBuf> {
        // 布局优先级与架构别名均取自资源，不能将两个根目录的必需文件拼成一套。
        let layout = self.layout;
        let files = self.libraries;
        layout.roots.iter().find_map(|root| {
            let base = proton.join(root);
            let modern = base.join(&layout.shared).join(&layout.base).join(&files.folder).join(&arch.aliases[0]);
            let legacy = base.join(&arch.lib).join(&layout.base).join(&files.folder);
            [modern, legacy].into_iter().find(|dir| readable(&dir.join(&files.required[0])))
        })
    }
}

pub(super) fn directory(files: &Value, kind: &str) -> Option<String> {
    let layer = Layer::parse(kind).ok()?;
    // 已选择的受管版本始终优先。预览按需查询，不建立临时副本。
    if let Some(selected) = files["graphics"][kind]["path"].as_str() {
        return Some(selected.to_owned());
    }
    let dir = layer.bundled(path(&files["proton"]), &layer.layout.x64)?;
    dir.to_str().map(str::to_owned)
}

pub(super) fn pe64(path: &Path) -> io::Result<bool> {
    // DLL 只读定长文件头，不适用安装器要求可执行入口节的检查。
    let file = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    let mut header = [0; 64];
    if !file.metadata()?.is_file() || file.read_exact_at(&mut header, 0).is_err() || &header[..2] != b"MZ" {
        return Ok(false);
    }
    // 只读取签名、Machine 和可选头魔数，拒绝截断或指回 DOS 头的偏移。
    let offset = u32::from_le_bytes(header[60..].try_into().expect("固定宽度 PE 偏移"));
    if offset < 64 || file.read_exact_at(&mut header[..26], u64::from(offset)).is_err() {
        return Ok(false);
    }
    // PE32+ 也用于 ARM64，必须同时确认 Machine 为 x86-64。
    Ok(&header[..6] == b"PE\0\0\x64\x86" && header[24..26] == [0x0b, 0x02])
}

// 保留目标架构，避免从已解析链接的规范路径反推位数。
struct Replacement {
    source: PathBuf,
    target: PathBuf,
    dll: String,
    x64: bool,
}

fn package_files(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    // 不沿包内软链接枚举其它目录，也不把包根祖先的名称当作架构。
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for item in fs::read_dir(dir)? {
            let item = item?;
            let kind = item.file_type()?;
            if kind.is_dir() {
                dirs.push(item.path());
            }
            if kind.is_file() {
                files.push(item.path().strip_prefix(root).expect("包内文件").to_owned());
            }
        }
    }
    Ok(files)
}

impl Arch {
    // 比较整个目录段，不能用文件名中恰好出现的 x64 标记判定架构。
    fn matches(&self, file: &Path) -> bool {
        let Some(dir) = file.parent() else { return false };
        dir.iter().any(|part| self.aliases.iter().any(|name| part.eq_ignore_ascii_case(name)))
    }
}

fn source(files: &[PathBuf], arch: &Arch, dll: &str) -> io::Result<Option<PathBuf>> {
    let mut matches = files.iter().filter(|file| {
        let same = file.file_name().is_some_and(|name| name.eq_ignore_ascii_case(dll));
        same && arch.matches(file)
    });
    // 两个匹配项没有可验证的优先级，不能依赖文件系统的枚举顺序。
    let first = matches.next();
    if matches.next().is_some() {
        return Err(io::Error::other("图形组件包含多个同架构的同名 DLL。"));
    }
    Ok(first.cloned())
}

// 在目标架构下优先查找原件，旧布局共用库目录时再查该目录本身。
fn builtin_file(base: &Path, arch: &Arch, name: &str) -> Option<PathBuf> {
    [base.join(&arch.aliases[0]).join(name), base.join(name)].into_iter().find(|file| readable(file))
}

impl Layer<'_> {
    fn builtin(&self, directory: &Path, arch: &Arch, dll: &str) -> io::Result<PathBuf> {
        let missing = || io::Error::other(format!("当前 Proton 缺少用于关闭 {} 的 Wine 组件。", self.label));
        let base = directory.ancestors().find(|dir| dir.ends_with(&self.layout.base)).ok_or_else(missing)?;
        // 停用时优先取同名原件。只有明确登记的槽位才允许复用其它原件。
        let fallback = self.libraries.restore.as_ref().and_then(|table| table.get(dll));
        builtin_file(base, arch, dll).or_else(|| fallback.and_then(|name| builtin_file(base, arch, name))).ok_or_else(missing)
    }

    // 选择了外部包时，即使文件不全也不能改用停用时的恢复规则。
    fn package(&self, selection: &Value) -> io::Result<Option<Vec<PathBuf>>> {
        if selection["disabled"] == true {
            return self.libraries.restore.as_ref().map(|_| None).ok_or_else(|| io::Error::other("该图形组件未声明停用恢复规则。"));
        }
        package_files(path(&selection["path"])).map(Some)
    }

    // 预检针对原版工具，正式暂存针对独占副本，两次都要核对链接目标。
    fn replacements(&self, proton: &Path, selection: &Value) -> io::Result<Vec<Replacement>> {
        let root = path(&selection["path"]);
        let files = self.package(selection)?;
        let mut copies = Vec::new();
        for arch in [&self.layout.x64, &self.layout.x86] {
            let Some(bundle) = self.bundled(proton, arch) else { continue };
            let directory = bundle.canonicalize()?;
            if !directory.starts_with(proton) || directory == proton {
                return Err(io::Error::other("Proton 的图形组件目录指向外部位置。"));
            }
            copies.extend(self.replacements_for(&directory, arch, (root, files.as_deref()))?);
        }
        if copies.is_empty() {
            return Err(io::Error::other("所选图形组件的 DLL 布局与当前 Proton 不兼容。"));
        }
        Ok(copies)
    }

    // 包和恢复原件的来源彼此独立，禁止用另一套来源补齐缺失文件。
    fn replacement_source(
        &self,
        (directory, arch, dll): (&Path, &Arch, &str),
        root: &Path,
        files: Option<&[PathBuf]>,
    ) -> io::Result<Option<PathBuf>> {
        match files {
            Some(files) => Ok(source(files, arch, dll)?.map(|file| root.join(file))),
            None => self.builtin(directory, arch, dll).map(Some),
        }
    }

    fn replacements_for(&self, directory: &Path, arch: &Arch, (root, files): (&Path, Option<&[PathBuf]>)) -> io::Result<Vec<Replacement>> {
        let mut copies = Vec::new();
        // 缺少的架构或可选 DLL 继续沿用 Proton 内置版本。
        for dll in self.libraries.dlls() {
            let target = directory.join(dll);
            if !readable(&target) {
                continue;
            }
            let input = self.replacement_source((directory, arch, dll), root, files)?;
            if let Some(source) = input {
                copies.push(Replacement { source, target, dll: dll.to_owned(), x64: arch.lib == self.layout.x64.lib });
            }
        }
        Ok(copies)
    }

    fn verify_bundled(&self, proton: &Path) -> io::Result<Value> {
        // 同一目录必须包含全部 x86-64 所需文件，不能跨布局拼凑。
        let dir = self
            .bundled(proton, &self.layout.x64)
            .filter(|dir| self.libraries.required.iter().all(|dll| pe64(&dir.join(dll)).unwrap_or(false)));
        let dir = dir.ok_or_else(|| {
            io::Error::other(format!("所选 Proton 缺少可读取的内置 64 位图形组件：{}", self.libraries.required.join("、")))
        })?;
        Ok(json!(dir))
    }

    fn verify(&self, proton: &Path, selection: &Value) -> io::Result<Value> {
        if selection.is_null() {
            return self.verify_bundled(proton);
        }
        // 停用仍须验证是否有可用于替换的 Wine 原件。
        let copies = self.replacements(proton, selection)?;
        if selection["disabled"] == true {
            return Ok(Value::Null);
        }
        self.verify_selected(&copies)?;
        Ok(selection["path"].clone())
    }

    fn verify_selected(&self, copies: &[Replacement]) -> io::Result<()> {
        // 同名 32 位文件或保留的内置 DLL 都不能证明选定的 64 位组件可用。
        for dll in &self.libraries.required {
            let required = copies.iter().find(|item| item.x64 && item.dll == *dll);
            let valid = required.is_some_and(|item| pe64(&item.source).unwrap_or(false));
            if !valid {
                return Err(io::Error::other(format!("所选图形组件缺少可替换的 64 位 DLL：{dll}")));
            }
        }
        Ok(())
    }
}

pub(super) fn verify(input: &Value) -> io::Result<Value> {
    let layer = Layer::parse(input["kind"].as_str().unwrap_or_default())?;
    layer.verify(path(&input["proton"]), &input["selection"])
}
