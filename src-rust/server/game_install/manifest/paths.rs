//! 正文路径是给 Windows 程序使用的名字；元数据白名单不适用于游戏文件树。

use super::invalid;
use std::{
    collections::{HashMap, hash_map::Entry},
    io,
};
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

/// 比较键而非落盘名称。先分解再完整折叠，可识别组合重音与多码点折叠。
pub(crate) fn component_key(name: &str) -> String {
    if name.is_ascii() { name.to_ascii_lowercase() } else { name.nfd().case_fold().nfc().collect() }
}

fn port_alias(stem: &str) -> bool {
    let Some((prefix, number)) = stem.split_at_checked(3) else {
        return false;
    };
    let port = prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT");
    port && matches!(number, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
}

fn reserved(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or_default().trim_end_matches(' ');
    // Windows 对扩展名之前的设备名也执行保留规则；串并口还有三个上标数字别名。
    ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].iter().any(|s| stem.eq_ignore_ascii_case(s)) || port_alias(stem)
}

fn forbidden(part: &str) -> bool {
    part.ends_with([' ', '.']) || part.chars().any(|c| c.is_control() || "\\:<>\"|?*".contains(c))
}

/// 只校验相对树名，不规范化或删掉用户能看见的路径字符。
pub(crate) fn validate_path(path: &str) -> io::Result<()> {
    // 不使用 Path::components 折叠点段；Linux 上单个 UTF-8 分量仍受 255 字节限制。
    for part in path.split('/') {
        if part.is_empty() || part.len() > 255 || forbidden(part) || reserved(part) {
            return Err(invalid(format!("游戏正文路径无效：{path:?}")));
        }
    }
    Ok(())
}

/// 游戏根与 Prefix、收据等宿主条目同级，不能用任意相对目录替代登记名。
pub(crate) fn validate_folder(folder: &str) -> io::Result<()> {
    validate_path(folder)?;
    // 拒绝宿主保留的隐藏条目，也在折叠后识别大小写不同的 Prefix。
    if folder.contains('/') || component_key(folder) == "prefix" || folder.starts_with('.') {
        return Err(invalid("已登记游戏文件夹不是合法的独立分量，或与 Prefix 冲突"));
    }
    Ok(())
}

// 节点存在扁平数组中，任意深度的相对路径都不会导致析构递归。
// 每个目录记录原文拼写；连目录大小写不一致的两条不同文件路径也必须拒绝。
pub(super) struct Tree<'a> {
    directories: Vec<HashMap<String, (&'a str, Node)>>,
}

impl Default for Tree<'_> {
    fn default() -> Self {
        Self { directories: vec![HashMap::new()] }
    }
}

#[derive(Clone, Copy)]
enum Node {
    Dir(usize),
    File(usize),
}

fn resolve<'a>(entry: Entry<'_, String, (&'a str, Node)>, name: &'a str, expected: Node) -> io::Result<Node> {
    let (spelling, node) = *entry.or_insert((name, expected));
    // Windows 会折叠部分差异，真正写盘时仍须沿用清单中唯一出现的拼写。
    if spelling != name || std::mem::discriminant(&node) != std::mem::discriminant(&expected) {
        return Err(invalid(format!("路径拼写或文件/目录用途冲突：{name}")));
    }
    Ok(node)
}

impl<'a> Tree<'a> {
    pub(super) fn add(&mut self, path: &'a str, index: usize) -> io::Result<Option<usize>> {
        self.insert(path, Some(index))
    }

    pub(super) fn add_dir(&mut self, path: &'a str) -> io::Result<()> {
        // 上游索引中的显式目录和已有文件祖先必须一致，不能与文件叶子重名。
        self.insert(path, None).map(|_| ())
    }

    fn insert(&mut self, path: &'a str, file: Option<usize>) -> io::Result<Option<usize>> {
        validate_path(path)?;
        let mut dir = 0;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            let next_dir = self.directories.len();
            let expected = file.filter(|_| parts.peek().is_none()).map_or(Node::Dir(next_dir), Node::File);
            let entry = self.directories[dir].entry(component_key(part));
            let node = resolve(entry, part, expected).map_err(|e| invalid(format!("{path}：{e}")))?;
            match node {
                Node::Dir(n) => dir = n,
                // 返回旧的成员序号供调用者核对摘要和长度，路径相同本身不足以去重。
                Node::File(i) => return Ok((Some(i) != file).then_some(i)),
            }
            // 只为新出现的中间目录建子表，文件叶子不分配子节点。
            if dir == next_dir {
                self.directories.push(HashMap::new());
            }
        }
        Ok(None)
    }
}
