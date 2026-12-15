//! 先验证整批文件再交付修改计划。宿主只在相同文件身份上发布，不会拿旧计划编辑新文件。
use super::*;
use crate::server::filesystem::{descriptor, open_existing, open_local_dir, open_local_file};
use std::{
    fs::{File, Metadata},
    io::Read,
    os::unix::fs::MetadataExt,
    path::PathBuf,
};

pub(super) struct Text {
    pub(super) text: String,
    bom: &'static [u8],
}

impl Text {
    fn parse_bytes(bytes: Vec<u8>, file: &Path) -> io::Result<Self> {
        let invalid_text = || invalid(format!("3DMigoto INI 无法按原编码读取：{}。", file.display()));
        // 只有 BOM 可以选择 UTF-16 字节序，解码错误直接传给调用者。
        let (bom, text): (&'static [u8], _) = match bytes.as_slice() {
            [255, 254, tail @ ..] => (&[255, 254], utf16(tail, u16::from_le_bytes).ok_or_else(invalid_text)?),
            [254, 255, tail @ ..] => (&[254, 255], utf16(tail, u16::from_be_bytes).ok_or_else(invalid_text)?),
            _ => utf8(bytes).ok_or_else(invalid_text)?,
        };
        Self::checked(bom, text, file)
    }

    // 不将无 BOM 的 UTF-16 或含 NUL 的二进制文件误识别为 UTF-8。
    fn checked(bom: &'static [u8], text: String, file: &Path) -> io::Result<Self> {
        if text.contains('\0') {
            return Err(invalid(format!("3DMigoto INI 的文本编码无法识别：{}。", file.display())));
        }
        Ok(Self { text, bom })
    }

    fn bytes(&self, text: &str) -> Vec<u8> {
        // 生成的插入片段不重复携带 BOM。
        match self.bom {
            [255, 254] => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            [254, 255] => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
            _ => text.as_bytes().to_vec(),
        }
    }

    pub(super) fn encoded(&self, text: &str) -> Vec<u8> {
        // 完整模板的第一个字节仍从原始文件头开始。
        let mut result = self.bom.to_vec();
        result.extend(self.bytes(text));
        result
    }

    // UTF-16 的代理对占两个编码单元，不能用 Unicode 字符数推导偏移。
    fn byte_len(&self, line: &str) -> usize {
        if self.bom.len() == 2 { line.encode_utf16().count() * 2 } else { line.len() }
    }

    fn offsets(&self) -> Vec<usize> {
        // 以原编码的字节位置交付插入点，避免将大型 Mod 配置通过 IPC 往返两次。
        let mut pos = self.bom.len();
        let mut positions = vec![];
        for line in self.text.split_inclusive('\n') {
            // 兼容旧扫描器的前缀判断，带后缀的触发器同样需要注释。
            let trimmed = line.trim_start_matches([' ', '\t', '\r']);
            if trigger(trimmed) {
                positions.push(pos);
            }
            pos += self.byte_len(line);
        }
        positions
    }
}

fn trigger(line: &str) -> bool {
    const KEY: &str = "checktextureoverride";
    line.as_bytes().first_chunk::<{ KEY.len() }>().is_some_and(|s| s.eq_ignore_ascii_case(KEY.as_bytes()))
}

fn utf8(bytes: Vec<u8>) -> Option<(&'static [u8], String)> {
    const BOM: &[u8] = &[239, 187, 191];
    match bytes.strip_prefix(BOM) {
        Some(tail) => Some((BOM, std::str::from_utf8(tail).ok()?.to_owned())),
        None => Some((&[], String::from_utf8(bytes).ok()?)),
    }
}

fn utf16(data: &[u8], convert: fn([u8; 2]) -> u16) -> Option<String> {
    // 奇数长度视为截断，不能丢弃尾字节继续保存。
    let (words, rest) = data.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    char::decode_utf16(words.iter().copied().map(convert)).collect::<Result<_, _>>().ok()
}

// 路径诊断使用实际条目，方便用户在原位置排查。
fn conflict(path: &Path) -> io::Error {
    invalid(format!("3DMigoto INI 路径冲突：{}。只能处理任务内自己拥有的普通文件和目录，不能使用链接。", path.display()))
}

// 工作区属于玩家，允许 umask 002 下由当前用户创建的 0775 目录及 0664 文件。
fn player(meta: &Metadata) -> io::Result<()> {
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}

pub(super) fn owned(dir: &File, path: &Path) -> io::Result<File> {
    let name = path.file_name().ok_or_else(|| conflict(path))?;
    // 与任务记录共用打开器，拒绝硬链接、特殊文件及跨挂载点路径。
    open_local_file(dir, name, player).ok().flatten().ok_or_else(|| conflict(path))
}

fn read_text(mut file: File, path: &Path) -> io::Result<Text> {
    let mut data = vec![];
    file.read_to_end(&mut data)?;
    Text::parse_bytes(data, path)
}

pub(super) fn template(path: &Path) -> io::Result<Text> {
    let parent = path.parent().ok_or_else(|| conflict(path))?;
    // 逐级禁止符号链接，读取模板不经由 Mod 的部署链接。
    let dir = open_existing(parent).map_err(|_| conflict(parent))?;
    verify_directory(&dir, parent)?;
    read_text(owned(&dir, path)?, path)
}

fn verify_directory(dir: &File, path: &Path) -> io::Result<()> {
    // 同时核对目录句柄和逻辑位置，祖先目录含链接或已遭移动时拒绝继续。
    if dir.metadata()?.uid() != rustix::process::geteuid().as_raw() || fs::read_link(descriptor(dir))? != path {
        return Err(conflict(path));
    }
    Ok(())
}

fn wildcard(name: &str, pattern: &str) -> bool {
    if pattern == "*.*" {
        return true;
    }
    // 按 Windows 文件名匹配 * 和 ?，回退到最近的星号，永不编译外部正则。
    // Windows 通配符按宽字符编码单元匹配。
    let name = name.encode_utf16().collect::<Vec<_>>();
    let pattern = pattern.encode_utf16().collect::<Vec<_>>();
    let (mut i, mut j, mut retry) = (0, 0, None);
    while i < name.len() {
        match pattern[j..].first().copied() {
            Some(42) => {
                j += 1;
                retry = Some((i, j));
            }
            Some(c) if c == 63 || c == name[i] => {
                i += 1;
                j += 1;
            }
            _ => {
                let Some((start, after)) = retry else { return false };
                i = start + 1;
                j = after;
                retry = Some((i, j));
            }
        }
    }
    pattern[j..].iter().all(|&c| c == 42)
}

// ShaderFixes 不应用 Include 的排除列表。
fn excluded(name: &str, patterns: Option<&[String]>) -> bool {
    patterns.is_some_and(|list| list.iter().any(|pattern| wildcard(name, pattern)))
}

// 不传可能被 JS 舍入的设备号、inode 或纳秒值。
pub(super) fn identity(info: &Metadata) -> String {
    let ns = info.ctime() as i128 * 1_000_000_000 + info.ctime_nsec() as i128;
    format!("{}:{}:{ns}", info.dev(), info.ino())
}

// 先在同一个目录快照中检查大小写冲突，发布时再独占目标名称。
fn disabled_name(path: &Path, name: &str, names: &[String]) -> io::Result<String> {
    let dest = format!("DISABLED_{name}");
    if names.iter().any(|s| s != name && (s.eq_ignore_ascii_case(&dest) || s.eq_ignore_ascii_case(name))) {
        return Err(invalid(format!("3DMigoto INI 禁用路径冲突：{} → {dest}，不会覆盖已有文件。", path.display())));
    }
    Ok(dest)
}

fn change(dir: &File, path: &Path, names: &[String]) -> io::Result<Option<Value>> {
    let file = owned(dir, path)?;
    // 不把无法无损编码的名称替换成另一个有效文件名。
    let name = path.file_name().and_then(|s| s.to_str()).ok_or_else(|| conflict(path))?;
    if path.to_str().is_none() {
        return Err(conflict(path));
    }
    // 读取正文前固定文件身份，发布前再与设备号、inode 和变更时间比对。
    let info = identity(&file.metadata()?);
    let mut edit = json!({"directory":path.parent(),"name":name,"identity":info});
    if name.eq_ignore_ascii_case("d3dx.ini") {
        let dest = disabled_name(path, name, names)?;
        edit["destination"] = json!(dest);
    } else {
        let text = read_text(file, path)?;
        // 重复运行时已注释的触发器不会再次命中。
        let offsets = text.offsets();
        if offsets.is_empty() {
            return Ok(None);
        }
        edit["offsets"] = json!(offsets);
        edit["bytes"] = json!(BASE64_STANDARD.encode(text.bytes("; ")));
    }
    Ok(Some(edit))
}

// 这些名称标识禁用的包及仓库，不能访问其子项。
fn skip(name: &str) -> bool {
    name == ".mods" || name.ends_with(".disable") || name.starts_with("disabled")
}

// 从父句柄打开真实子目录，不重新按绝对路径穿过玩家可修改的目录树。
fn child_dir(dir: &File, path: &Path) -> io::Result<File> {
    let name = path.file_name().ok_or_else(|| conflict(path))?;
    open_local_dir(dir, name, player).map_err(|_| conflict(path))
}

fn file_names(entries: &[fs::DirEntry]) -> Vec<String> {
    entries.iter().map(|item| item.file_name().to_string_lossy().into_owned()).collect()
}

fn walk(dir: File, path: PathBuf, (patterns, edits): (Option<&[String]>, &mut Vec<Value>)) -> io::Result<()> {
    verify_directory(&dir, &path)?;
    // 枚举从已打开的父目录出发，后续打开仍基于该句柄。
    let entries = fs::read_dir(descriptor(&dir))?.collect::<io::Result<Vec<_>>>()?;
    let names = file_names(&entries);
    let parent = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    // 排除项只作用于文件名和直接父目录，禁用目录才跳过整棵子树。
    let blocked = excluded(&parent, patterns);
    for item in entries {
        let lower = item.file_name().to_string_lossy().to_lowercase();
        if skip(&lower) {
            continue;
        }
        let child = path.join(item.file_name());
        if item.file_type()?.is_dir() {
            let next = child_dir(&dir, &child)?;
            walk(next, child, (patterns, edits))?;
        } else if wanted(&lower, patterns, blocked) {
            edits.extend(change(&dir, &child, &names)?);
        }
    }
    Ok(())
}

fn wanted(name: &str, patterns: Option<&[String]>, blocked: bool) -> bool {
    if blocked {
        return false;
    }
    if patterns.is_none() {
        return name == "d3dx.ini";
    }
    name.ends_with(".ini") && !excluded(name, patterns)
}

fn folder(game: &Path, target: &Path) -> io::Result<Option<File>> {
    // 允许尚未创建的工作区，路径冲突或权限错误必须中止处理。
    let mut dir = open_existing(game).map_err(|_| conflict(game))?;
    verify_directory(&dir, game)?;
    for name in target.strip_prefix(game).map_err(|_| conflict(target))? {
        match open_local_dir(&dir, name, player) {
            Ok(next) => dir = next,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(conflict(target)),
        }
    }
    Ok(Some(dir))
}

pub(super) fn collect(paths: &Value, patterns: &[String], edits: &mut Vec<Value>) -> io::Result<()> {
    let game = runtime_files::path(&paths["game"]);
    // ShaderFixes 只检查可能遮蔽主配置的 d3dx.ini，不改写其他文件。
    for (key, filter) in [("mods", Some(patterns)), ("shaders", None)] {
        let target = runtime_files::path(&paths[key]);
        if let Some(dir) = folder(game, target)? {
            walk(dir, target.to_owned(), (filter, edits))?;
        }
    }
    Ok(())
}
