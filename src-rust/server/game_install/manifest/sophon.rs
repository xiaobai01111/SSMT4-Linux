//! 从交付单读取官方全量索引；只冻结压缩对象与正文映射，不运行厂商逻辑。

use super::{Asset, ChunkBlock, ChunkFile, Hash, SophonComponent, hex, invalid, paths::Tree, validate::source_url};
use md5::{Digest, Md5};
use prost::Message;
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    io::{self, Read},
};

// 官方声明只约束这一份索引；正文块的长度来自其各自的记录。
const INDEX_LIMIT: u64 = 32 * 1024 * 1024;
const TARGET_LIMIT: u64 = 128 * 1024 * 1024;
const WINDOW_LOG: u32 = 25;
const EMPTY_MD5: &str = "d41d8cd98f00b204e9800998ecf8427e";
// 当前全量索引的普通文件为 0；已知目录为 64，不猜测其他标志的含义。
const FILE: i32 = 0;
const DIRECTORY: i32 = 64;

// 字段编号对应 fischl-rs 51dce5a 的 proto/SophonManifest.proto。
#[derive(Message)]
struct Manifest {
    #[prost(message, repeated, tag = "1")]
    files: Vec<ManifestFile>,
}

#[derive(Message)]
struct ManifestFile {
    // 文件名按目标游戏的相对树路径检查，而不是 URL 分量规则。
    #[prost(string, tag = "1")]
    name: String,
    #[prost(message, repeated, tag = "2")]
    chunks: Vec<ManifestChunk>,
    #[prost(int32, tag = "3")]
    kind: i32,
    #[prost(uint64, tag = "4")]
    size: u64,
    #[prost(string, tag = "5")]
    md5: String,
}

#[derive(Message)]
struct ManifestChunk {
    // 下载对象名与正文路径无关，文件内的顺序由独立的字节偏移决定。
    #[prost(string, tag = "1")]
    name: String,
    #[prost(uint64, tag = "3")]
    offset: u64,
    #[prost(uint64, tag = "4")]
    size: u64,
    #[prost(uint64, tag = "5")]
    unpacked: u64,
    // 字段 7 才是压缩对象的 MD5；不为未使用的字段分配字符串。
    #[prost(string, tag = "7")]
    md5: String,
}

struct Component {
    // 存规范化的目录 URL，多个组件可能共用同一个 CDN 目录。
    prefix: String,
    manifest: Manifest,
}

fn prefix(raw: &str) -> io::Result<String> {
    let error = || invalid("Sophon 压缩块基址无效或包含查询参数");
    let mut url = source_url(raw).map_err(|_| error())?;
    // 基址只提供目录，查询参数不能嵌入所有块的固定地址。
    let has_query = url.query().is_some();
    if has_query {
        return Err(error());
    }
    // 只能在已有 URL 的路径尾部追加分隔符，不再解析新的基址。
    url.path_segments_mut().map_err(|_| error())?.pop_if_empty().push("");
    Ok(url.into())
}

fn unpack(compressed: &[u8], bytes: u64) -> io::Result<Vec<u8>> {
    let decode_error = |_| invalid("Sophon 索引 Zstandard 解码失败");
    let mut decoder = zstd::stream::read::Decoder::with_buffer(compressed).map_err(decode_error)?;
    // 同时限制窗口和输出，声明长度之外只探测一个字节，也检查完整帧结尾。
    decoder.window_log_max(WINDOW_LOG).map_err(decode_error)?;
    let mut unpacked = vec![0; bytes as usize];
    decoder.read_exact(&mut unpacked).map_err(|_| invalid("Sophon 索引无法解码到声明长度"))?;
    // 刚好填满输出缓冲区不等于解码结束，必须继续读取至帧结束。
    if decoder.read(&mut [0]).map_err(decode_error)? != 0 {
        return Err(invalid("Sophon 索引解码长度超过声明"));
    }
    Ok(unpacked)
}

fn md5_number(value: &str) -> Option<u128> {
    // 冻结计划沿用项目的固定长度小写十六进制摘要表示。
    if !hex(value, 32) {
        return None;
    }
    u128::from_str_radix(value, 16).ok()
}

fn load(target: SophonComponent, read: &mut impl FnMut(&str) -> io::Result<Vec<u8>>) -> io::Result<Component> {
    // 用外部声明分配缓冲前先验证限额，压缩数据本身不能决定分配大小。
    if target.unpacked_bytes > INDEX_LIMIT {
        return Err(invalid("Sophon 索引声明长度超过 32 MiB"));
    }
    let expected = md5_number(&target.unpacked_md5).ok_or_else(|| invalid("Sophon 索引 MD5 无效"))?;
    let prefix = prefix(&target.chunk_prefix)?;
    // 读取回调只打开当前交付单成员，并在交付压缩字节之前验证其 SHA-256。
    let compressed = read(&target.manifest)?;
    let unpacked = unpack(&compressed, target.unpacked_bytes)?;
    // 官方摘要绑定的是解码后的 protobuf；交付单摘要绑定的是原压缩字节。
    if u128::from_be_bytes(Md5::digest(&unpacked).into()) != expected {
        return Err(invalid("Sophon 索引解码后 MD5 不匹配"));
    }
    let decoded = Manifest::decode(unpacked.as_slice());
    let manifest = decoded.map_err(|_| invalid("Sophon 索引 protobuf 无效"))?;
    Ok(Component { prefix, manifest })
}

fn directory<'a>(file: &'a ManifestFile, tree: &mut Tree<'a>) -> io::Result<()> {
    if file.size != 0 || !file.chunks.is_empty() || !matches!(file.md5.as_str(), "" | EMPTY_MD5) {
        return Err(invalid("Sophon 目录包含正文数据"));
    }
    // 目录不生成下载资产，但仍须与其他组件的显式或隐式目录同名同用途。
    tree.add_dir(&file.name).map_err(|_| invalid("Sophon 目录路径无效或冲突"))
}

fn file_md5(file: &ManifestFile) -> io::Result<&str> {
    // proto3 的空字符串并不能证明非空正文，仅空文件可以补全其固定摘要。
    let mut md5 = file.md5.as_str();
    if file.size == 0 && md5.is_empty() {
        md5 = EMPTY_MD5;
    }
    if !hex(md5, 32) || (file.size == 0 && md5 != EMPTY_MD5) {
        return Err(invalid("Sophon 正文 MD5 无效"));
    }
    Ok(md5)
}

struct FileProofs<'a> {
    tree: Tree<'a>,
    unique: Vec<(u64, &'a str)>,
}

impl<'a> FileProofs<'a> {
    fn shared(&mut self, file: &'a ManifestFile) -> io::Result<bool> {
        match file.kind {
            DIRECTORY => directory(file, &mut self.tree).map(|()| false),
            FILE => self.file(file),
            _ => Err(invalid("Sophon 索引含不支持的条目类型")),
        }
    }

    fn file(&mut self, file: &'a ManifestFile) -> io::Result<bool> {
        // 只有同路径、同长度且整文件 MD5 相同的记录才能共享一个输出。
        let proof = (file.size, file_md5(file)?);
        let first = self.tree.add(&file.name, self.unique.len())?;
        let Some(index) = first else {
            self.unique.push(proof);
            return Ok(false);
        };
        if self.unique[index] != proof {
            return Err(invalid("Sophon 同名正文内容冲突"));
        }
        Ok(true)
    }
}

fn repeated_files(components: &[Component]) -> io::Result<HashSet<usize>> {
    let mut proofs = FileProofs { tree: Tree::default(), unique: Vec::new() };
    let mut repeated = HashSet::new();
    // 检查跨组件路径后再移动 protobuf 中的字符串；不用复制正文名称。
    for (index, file) in components.iter().flat_map(|c| &c.manifest.files).enumerate() {
        if proofs.shared(file)? {
            repeated.insert(index);
        }
    }
    Ok(repeated)
}

fn chunk_name(name: &str) -> bool {
    // 仅允许一个 URL 非保留字节分量，拒绝编码分隔符、绝对地址和点路径。
    !name.is_empty() && !matches!(name, "." | "..") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
}

fn block_end(chunk: &ManifestChunk, offset: u64, size: u64) -> io::Result<u64> {
    if chunk.offset != offset || chunk.size == 0 || chunk.unpacked == 0 {
        return Err(invalid("Sophon 压缩块长度无效或偏移不连续"));
    }
    // 比较上界之前先检测溢出，不能把越界区间当作下一块的有效起点。
    offset.checked_add(chunk.unpacked).filter(|end| *end <= size).ok_or_else(|| invalid("Sophon 压缩块超出正文长度"))
}

struct BlockEntry {
    asset: usize,
    bytes: u64,
}

#[derive(Default)]
struct Blocks {
    // 按压缩摘要寻址；不同组件引用同一块时共享缓存和受验证的镜像。
    index: HashMap<u128, BlockEntry>,
    assets: Vec<Asset>,
}

fn mirror(asset: &mut Asset, prefix: &str, chunk: &ManifestChunk) {
    // 同一地址反复出现时直接复用，先比较字串再分配新的 URL。
    if !asset.urls.iter().any(|url| url.strip_prefix(prefix) == Some(chunk.name.as_str())) {
        asset.urls.push(format!("{prefix}{}", chunk.name));
    }
}

fn shared_block(asset: &mut Asset, bytes: u64, (prefix, chunk): (&str, &ManifestChunk)) -> io::Result<()> {
    // 同一个缓存对象在所有引用者处必须有同样的压缩量和展开量。
    if asset.size != chunk.size || bytes != chunk.unpacked {
        return Err(invalid("Sophon 相同压缩摘要的块长度冲突"));
    }
    mirror(asset, prefix, chunk);
    Ok(())
}

impl Blocks {
    fn add(&mut self, chunk: ManifestChunk, prefix: &str) -> io::Result<ChunkBlock> {
        if !chunk_name(&chunk.name) {
            return Err(invalid("Sophon 压缩块名称不是安全 URL 分量"));
        }
        let digest = md5_number(&chunk.md5).ok_or_else(|| invalid("Sophon 压缩块 MD5 无效"))?;
        let asset = match self.index.entry(digest) {
            Entry::Occupied(slot) => {
                let entry = slot.get();
                shared_block(&mut self.assets[entry.asset], entry.bytes, (prefix, &chunk))?;
                entry.asset
            }
            Entry::Vacant(slot) => {
                let asset = self.assets.len();
                slot.insert(BlockEntry { asset, bytes: chunk.unpacked });
                // 使用压缩摘要作缓存叶名，远端对象名只能附加在已认证的 URL 前缀后。
                self.assets.push(Asset {
                    path: format!("{}.zst", chunk.md5),
                    urls: vec![format!("{prefix}{}", chunk.name)],
                    size: chunk.size,
                    hash: Hash::Md5(chunk.md5),
                });
                asset
            }
        };
        Ok(ChunkBlock { asset, bytes: chunk.unpacked })
    }
}

fn build_file(mut file: ManifestFile, prefix: &str, blocks: &mut Blocks) -> io::Result<ChunkFile> {
    // 块的排布取决于文件偏移，而不是 protobuf 中重复字段的出现次序。
    file.chunks.sort_unstable_by_key(|chunk| chunk.offset);
    let mut output = Vec::with_capacity(file.chunks.len());
    let mut offset = 0;
    // 验证连续覆盖，既不能重叠引用，也不能留下未定义的稀疏区。
    for chunk in file.chunks {
        offset = block_end(&chunk, offset, file.size)?;
        output.push(blocks.add(chunk, prefix)?);
    }
    if offset != file.size {
        return Err(invalid("Sophon 压缩块没有覆盖整份正文"));
    }
    if file.md5.is_empty() {
        file.md5 = EMPTY_MD5.to_owned();
    }
    Ok(ChunkFile { path: file.name, size: file.size, md5: file.md5, blocks: output })
}

#[derive(Default)]
struct Build {
    blocks: Blocks,
    files: Vec<ChunkFile>,
    seen: usize,
}

impl Build {
    fn append(&mut self, component: Component, repeated: &HashSet<usize>) -> io::Result<()> {
        // 两次扫描都计入目录，已认证的重复正文不会新建一套下载对象。
        for file in component.manifest.files {
            let index = self.seen;
            self.seen += 1;
            if file.kind == FILE && !repeated.contains(&index) {
                self.files.push(build_file(file, &component.prefix, &mut self.blocks)?);
            }
        }
        Ok(())
    }
}

fn check_budget(components: &[SophonComponent]) -> io::Result<()> {
    // 单个组件和合计都必须受限，否则重复引用会放大同一份已交付数据。
    let total = components.iter().fold(0u64, |total, row| total.saturating_add(row.unpacked_bytes));
    if !(1..=TARGET_LIMIT).contains(&total) {
        return Err(invalid("Sophon 目标索引总量超限或为空"));
    }
    Ok(())
}

/// 先确认各份清单的本地与官方凭据，再合并跨组件的正文和压缩块证据。
pub(super) fn compile(
    components: Vec<SophonComponent>,
    mut read: impl FnMut(&str) -> io::Result<Vec<u8>>,
) -> io::Result<(Vec<Asset>, Vec<ChunkFile>)> {
    check_budget(&components)?;
    let components = components.into_iter().map(|target| load(target, &mut read)).collect::<io::Result<Vec<_>>>()?;
    let repeated = repeated_files(&components)?;
    let mut result = Build::default();
    for component in components {
        result.append(component, &repeated)?;
    }
    Ok((result.blocks.assets, result.files))
}
