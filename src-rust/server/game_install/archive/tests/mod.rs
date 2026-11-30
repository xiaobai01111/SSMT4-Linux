//! 性质测试之外保留真实压缩器互操作证据：比较实际输出字节，不用列表或退出码冒充解包成功。

mod failures;
mod rar;

use super::{ArchiveFormat, Spec, Volume, extract};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::{TempDir, tempdir};

// 这些命令只在测试夹具中生成介质；生产解包不借助 PATH 中的工具。
fn command(dir: &Path, bin: &str, args: &[&str]) -> Vec<u8> {
    let output = Command::new(bin).args(args).current_dir(dir).output().unwrap();
    assert!(output.status.success(), "{bin} {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    output.stdout
}

// 使用真实文件捕获边界，而且错误中要保留损坏夹具的具体名称。
fn store(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) {
    let path = path.as_ref();
    let result = fs::write(path, bytes);
    result.unwrap_or_else(|e| panic!("写入测试文件 {}：{e}", path.display()));
}

fn contents(path: impl AsRef<Path>) -> Vec<u8> {
    let path = path.as_ref();
    let result = fs::read(path);
    result.unwrap_or_else(|e| panic!("读取测试文件 {}：{e}", path.display()))
}

fn volume(path: &Path) -> Volume {
    // 和生产一样固定已打开的介质句柄，并在测试里检查每卷的声明长度。
    let file = File::open(path).unwrap();
    Volume { length: file.metadata().unwrap().len(), name: path.file_name().unwrap().to_str().unwrap().to_owned(), file }
}

// 每次尝试独占一个新目录，使先前失败留下的文件不参与下一项判断。
fn unpack(volumes: &[Volume], format: &ArchiveFormat, root: (&str, u64)) -> io::Result<TempDir> {
    let out = tempdir()?;
    let target = File::open(out.path())?;
    extract(volumes, &target, (Spec { root: root.0, format, unpacked_bytes: root.1 }, &|_| {}))?;
    Ok(out)
}

struct Source {
    dir: TempDir,
    body: Vec<u8>,
}
impl Source {
    fn new() -> Self {
        let dir = tempdir().unwrap();
        let wrapped = dir.path().join("Bundle/中文 路径");
        fs::create_dir_all(&wrapped).unwrap();
        // 固定二进制正文，以无压缩 7z 生成多个真实字节分卷；空文件也必须保留。
        let body: Vec<u8> = (0u32..19000).map(|i| i.wrapping_mul(0x45d9f3b).rotate_left(i % 17) as u8).collect();
        store(wrapped.join("CursorHi@1.25x.png"), &body);
        store(wrapped.join("play.exe"), b"");
        Self { dir, body }
    }

    fn verify(&self, volumes: &[Volume], format: &ArchiveFormat) {
        // 清单预算只计正文；包装目录和空文件都不贡献逻辑字节。
        let out = unpack(volumes, format, ("Bundle", self.body.len() as u64)).unwrap();
        let nested = out.path().join("中文 路径");
        assert_eq!(contents(nested.join("CursorHi@1.25x.png")), self.body);
        assert!(contents(nested.join("play.exe")).is_empty());
        // 不应多出包装目录、目录条目本身或被错误执行的 EXE 产物。
        assert_eq!(fs::read_dir(nested).unwrap().count(), 2);
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 1);
    }
}

// 夹具名用固定宽度编号；真实部署按清单顺序，而非按目录枚举顺序。
fn sorted_volumes(dir: &Path, prefix: &str) -> Vec<Volume> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.file_name().unwrap().to_str().unwrap().starts_with(prefix))
        .collect();
    paths.sort();
    paths.iter().map(|p| volume(p)).collect()
}

#[test]
fn seekable_seven_zip_single_and_byte_volumes() {
    let source = Source::new();
    let dir = source.dir.path();
    // 单容器先校验工具互操作，再用同一目录测试任意位置的字节分片。
    command(dir, "7z", &["a", "-mx=0", "single.7z", "Bundle"]);
    source.verify(&[volume(&dir.join("single.7z"))], &ArchiveFormat::SevenZip);
    command(dir, "7z", &["a", "-mx=0", "-v4k", "split.7z", "Bundle"]);
    let mut volumes = sorted_volumes(dir, "split.7z.");
    assert!(volumes.len() >= 3);
    source.verify(&volumes, &ArchiveFormat::SevenZip);
    // 第一卷仍在、总长度不变，交换中间卷也必须由解码/CRC 检出，而非输出坏正文。
    volumes.swap(1, 2);
    let check = || unpack(&volumes, &ArchiveFormat::SevenZip, ("Bundle", source.body.len() as u64));
    assert!(check().is_err());
    // 丢卷会破坏结束头的偏移，不能与等长乱序归为同一个反例。
    let missing = volumes.remove(1);
    assert!(missing.name.starts_with("split.7z."));
    assert!(unpack(&volumes, &ArchiveFormat::SevenZip, ("Bundle", source.body.len() as u64)).is_err());
}

#[test]
fn ordinary_zip_split_between_arbitrary_bytes() {
    let source = Source::new();
    let dir = source.dir.path();
    command(dir, "7z", &["a", "-tzip", "-mx=0", "whole.zip", "Bundle"]);
    // 分切之后仍使用 ZIP 逻辑单磁盘标记，和原生跨盘 ZIP 区分。
    source.verify(&[volume(&dir.join("whole.zip"))], &ArchiveFormat::Zip);
    let data = fs::read(dir.join("whole.zip")).unwrap();
    // 非对齐切分覆盖 seek 返回跨卷头部的情况，不依赖后缀或临时拼接。
    for (i, chunk) in data.chunks(2033).enumerate() {
        store(dir.join(format!("chunk{i:04}")), chunk);
    }
    source.verify(&sorted_volumes(dir, "chunk"), &ArchiveFormat::Zip);
}

#[test]
fn tar_native_compression_filters_and_plain() {
    let source = Source::new();
    let dir = source.dir.path();
    command(dir, "tar", &["-cf", "input.tar", "Bundle"]);
    // 未压缩版本先证明夹具没有过滤器也可完整解包。
    source.verify(&[volume(&dir.join("input.tar"))], &ArchiveFormat::Tar);
    // 使用同一 tar 正文作为各过滤器的输入，字节差异可明确归因到解码路径。
    for codec in ["gzip", "xz", "zstd"] {
        let compressed = command(dir, codec, &["-c", "input.tar"]);
        let path = dir.join(codec);
        store(&path, compressed);
        source.verify(&[volume(&path)], &ArchiveFormat::Tar);
    }
}
