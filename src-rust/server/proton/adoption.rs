//! 重建业务库时按真实发布树重新登记，不移动负载、不联网，也不从缓存路径授予卸载权。

use super::{
    kind::Kind,
    layout, legacy,
    library::{Library, Receipt, read_receipt_with_file},
    registry::{self, Row},
};
use crate::server::filesystem::descriptor;
use std::{
    collections::HashSet,
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
};

#[cfg(test)]
mod tests;

/// 扫描快照只保存登记所需的事实，提交前重新检查收据和目录身份。
struct Candidate {
    family: String,
    version: String,
    receipt: Receipt,
    identity: [u8; 16],
    marker: Marker,
    package: &'static str,
    direct_family: bool,
}

// 同一块盘上的不同收据可具有相同内容，设备号和 inode 共同标识原件。
type Marker = (u64, u64, i64, i64);

// 读出的目录身份与解码正文共享同一份打开的文件。
fn receipt_object(kind: Kind, tree: &File) -> io::Result<(Receipt, Marker)> {
    // 描述符来自实际解码的收据，避免同内容的另一个 inode 继承确认。
    let (receipt, marker) = read_receipt_with_file(kind, tree)?;
    let stat = marker.metadata()?;
    Ok((receipt, (stat.dev(), stat.ino(), stat.ctime(), stat.ctime_nsec())))
}

// 旧收据没有冻结路径，只接受分配器能够生成的普通名或同身份的限定名。
fn component(name: &str, display: &str, suffix: Option<&str>) -> io::Result<bool> {
    if layout::component(display, None)? == name {
        return Ok(true);
    }
    match suffix {
        Some(key) if !key.is_empty() => Ok(layout::component(display, Some(key))? == name),
        _ => Ok(false),
    }
}

impl Candidate {
    fn inspect(library: &Library, family: (&str, &File), version: String) -> io::Result<Option<Self>> {
        let tree = layout::local_dir(family.1, &version)?;
        // 没有标记的版本目录可能由用户手工放置，不授予管理权。
        let (receipt, marker) = match receipt_object(library.kind, &tree) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let Some((package, direct_family)) = classification((library.kind, &tree), &receipt, (family.0, &version))? else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "无法确认此目录中的组件收据归属"));
        };
        Ok(Some(Self { family: family.0.into(), version, receipt, marker, package, direct_family, identity: layout::identity(&tree)? }))
    }

    // 在类别锁内重新打开发布的目录，检查后才写登记。
    fn adopt(&self, library: &Library) -> io::Result<()> {
        library.roots_attached()?;
        let family = layout::local_dir(&library.published_root, &self.family)?;
        let tree = layout::local_dir(&family, &self.version)?;
        // 枚举之后可能发生交换。提交前重新打开实际名字，同时核对 inode 与完整收据。
        let proof = receipt_object(library.kind, &tree)?;
        if self.identity != layout::identity(&tree)? || (&self.receipt, self.marker) != (&proof.0, proof.1) {
            return Err(io::Error::other("重建登记前版本树或收据已被替换"));
        }
        registry::adopt(library.kind, &self.receipt, (&self.family, &self.version, self.package))
    }
}

// 展示可来自外部库，但登记和卸载授权只接受当前用户独占、不可由组写入的标记。
pub(super) fn registered_evidence(kind: Kind, tree: &File, row: &Row) -> io::Result<(Receipt, File)> {
    let (receipt, marker) = read_receipt_with_file(kind, tree)?;
    let site = (row.family_dir.as_str(), row.version_dir.as_str());
    // 即使收据正文匹配，其他用户可以写的标记也不能作为原件。
    if !private_marker(&marker)?
        || !row.matches(&receipt)
        || !classification((kind, tree), &receipt, site)?.is_some_and(|(package, _)| package == row.package_type)
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "组件收据或发布位置不符"));
    }
    Ok((receipt, marker))
}

fn private_marker(marker: &File) -> io::Result<bool> {
    let stat = marker.metadata()?;
    Ok(stat.nlink() == 1 && stat.uid() == rustix::process::geteuid().as_raw() && stat.mode() & 0o022 == 0)
}

fn classification((kind, tree): (Kind, &File), r: &Receipt, (family, version): (&str, &str)) -> io::Result<Option<(&'static str, bool)>> {
    // 旧收据可以省略代次，显式零值或负数却无法成为业务登记。
    if r.install_job.is_some_and(|id| id <= 0) {
        return Ok(None);
    }
    if let Some(site) = &r.published {
        // 新安装已有路径签名；运行时文件后来损坏也不丢失原安装及合法卸载权。
        return Ok((site.family_dir == family && site.version_dir == version && r.install_job.is_some()).then_some(("binary", true)));
    }
    from_legacy((kind, tree), r, (family, version))
}

// 对旧版显示字段作与原分配器一致的兜底，不接受随意挪动后的版本目录名。
fn from_legacy((kind, tree): (Kind, &File), r: &Receipt, (family, version): (&str, &str)) -> io::Result<Option<(&'static str, bool)>> {
    let label = if r.version.is_empty() { &r.id } else { &r.version };
    if !component(version, label, Some(&r.id))? {
        return Ok(None);
    }
    // 无路径签名时单独一张 marker 不足以认领用户目录；另需本类真实负载佐证。
    let package = legacy::disk_package(kind, tree);
    if package == "unknown" {
        return Ok(None);
    }
    let display = if r.family.is_empty() { "其他本地版本" } else { &r.family };
    Ok(Some((package, component(family, display, r.family_id.as_deref())?)))
}

// 只枚举合法 UTF-8 发布路径；
// 隐藏暂存名和指向外部树的链接都不是待接管版本。
pub(super) fn visible(entry: fs::DirEntry) -> io::Result<Option<String>> {
    if !entry.file_type()?.is_dir() {
        return Ok(None);
    }
    Ok(entry.file_name().into_string().ok().filter(|name| layout::frozen(name)))
}

struct Scan<'a> {
    library: &'a Library,
    occupied: HashSet<(&'a str, &'a str)>,
    pending: Vec<Candidate>,
    warnings: &'a mut Vec<String>,
}

impl Scan<'_> {
    // 打开家族目录后都通过其描述符枚举，以免中途被换绑。
    fn family(&mut self, item: fs::DirEntry) -> io::Result<()> {
        let Some(name) = visible(item)? else {
            return Ok(());
        };
        let parent = layout::local_dir(&self.library.published_root, &name)?;
        for item in fs::read_dir(descriptor(&parent))? {
            let result = item.and_then(|entry| self.version((&name, &parent), entry));
            if let Err(error) = result {
                self.warnings.push(format!("{name}：{error}"));
            }
        }
        Ok(())
    }

    fn version(&mut self, family: (&str, &File), entry: fs::DirEntry) -> io::Result<()> {
        // 现有登记和未结意图优先于磁盘扫描；
        // 不能用新收据放宽登记中冻结的所有权字段。
        let Some(version) = visible(entry)? else {
            return Ok(());
        };
        if self.occupied.contains(&(family.0, version.as_str())) {
            return Ok(());
        }
        let candidate = Candidate::inspect(self.library, family, version)?;
        self.pending.extend(candidate);
        Ok(())
    }
}

pub(super) fn recover(library: &Library, rows: &[Row], warnings: &mut Vec<String>) -> io::Result<()> {
    // 已经登记或仍有未结意图的目录由原业务流程管理。
    let occupied = rows.iter().map(|row| (row.family_dir.as_str(), row.version_dir.as_str())).collect();
    let mut scan = Scan { library, occupied, pending: Vec::new(), warnings };
    for item in fs::read_dir(descriptor(&library.published_root))? {
        if let Err(error) = item.and_then(|entry| scan.family(entry)) {
            scan.warnings.push(error.to_string());
        }
    }
    // 收据被复制到多个版本名时，不以目录枚举顺序决定哪一个有权代表该附件。
    scan.submit(rows);
    Ok(())
}

impl Scan<'_> {
    // 全树枚举结束后才分组，两个家族中同号的附件也会被识别。
    fn submit(&mut self, rows: &[Row]) {
        self.pending.sort_unstable_by(|a, b| a.receipt.id.cmp(&b.receipt.id));
        let sources = established(rows, &self.pending);
        for group in self.pending.chunk_by(|a, b| a.receipt.id == b.receipt.id) {
            if let Err(error) = adopt_unique(self.library, group, &sources) {
                self.warnings.push(format!("{}：{error}", group[0].receipt.id));
            }
        }
    }
}

impl Candidate {
    // 旧收据的家族曾更名时，另一个已确认安装可以证明同一来源。
    fn eligible(&self, sources: &HashSet<(&str, &str)>) -> bool {
        let source = self.receipt.family_id.as_deref().map(|id| (id, self.family.as_str()));
        self.direct_family || source.is_some_and(|site| sources.contains(&site))
    }
}

/// 歧义是按附件处理的：拒绝这一组不妨碍其他版本的独立恢复。
fn adopt_unique(library: &Library, group: &[Candidate], sources: &HashSet<(&str, &str)>) -> io::Result<()> {
    let [candidate] = group else {
        return Err(io::Error::other("多个已发布目录使用同一安装收据"));
    };
    if candidate.eligible(sources) {
        return candidate.adopt(library);
    }
    Ok(())
}

fn established<'a>(rows: &'a [Row], candidates: &'a [Candidate]) -> HashSet<(&'a str, &'a str)> {
    // 上游可能先后改过显示名。旧收据自身无法解释目录时，只接受同来源的独立已证实例。
    let known = rows.iter().filter(|r| r.state == "installed").filter_map(|r| Some((r.family_id.as_deref()?, r.family_dir.as_str())));
    // 只使用可独立证明所属家族的候选来佐证旧安装。
    let found = candidates.iter().filter(|c| c.direct_family).filter_map(|c| Some((c.receipt.family_id.as_deref()?, c.family.as_str())));
    known.chain(found).collect()
}
