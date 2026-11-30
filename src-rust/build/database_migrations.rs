//! 确定可执行文件支持的迁移目录，发布构建不依赖运行时 SQL 文件。
//!
//! 发行从 V1 基线开始；从 V2 起的正式增量须连续保留。
//! 新基线可以缩短空库的建库路径，但不能取代旧库所需的同版本增量。
//! 开发版本接在正式尾部；发布前必须合并，避免临时版本成为正式历史。

use std::{
    fs::{self, DirEntry, File},
    io::{self, Write},
    path::Path,
};

const BASELINES: &str = "src-rust/databases/baselines";
const RELEASES: &str = "src-rust/databases/migrations";
const DEV: &str = "src-rust/databases/dev";
const FIRST_BASELINE: i32 = 1;
const FIRST_BASELINE_NAME: &str = "V1__launcher.sql";

pub(crate) enum Mode {
    Production,
    Debug,
    Tagged,
}

impl Mode {
    pub(crate) fn from_build(debug: bool, tagged: bool) -> Self {
        // 即使标签为空或构建为调试档，也不能嵌入开发迁移；标签有效性由发布元数据校验。
        match (debug, tagged) {
            (_, true) => Self::Tagged,
            (true, false) => Self::Debug,
            (false, false) => Self::Production,
        }
    }
}

/// 仅由 Cargo 调用；根目录另行传入，验证清单时不必切换当前目录。
pub(crate) fn emit(root: &Path, out: &Path, mode: Mode) -> io::Result<()> {
    // 新增、删除和修改目录中的 SQL 都应重新生成清单。
    for path in [BASELINES, RELEASES, DEV] {
        println!("cargo:rerun-if-changed={path}");
    }
    println!("cargo:rustc-check-cfg=cfg(ssmt4_database_dev)");

    // 先完成所有校验，再覆盖上一轮生成的清单。
    let catalog = Catalog::load(root, mode)?;
    let path = out.join("database_migrations.rs");
    let mut output = at_path(&path, File::create(&path))?;
    at_path(&path, catalog.render_to(&mut output))?;
    // cfg 表示支持开发目录，不要求该目录已有开发文件。
    if catalog.development.is_some() {
        println!("cargo:rustc-cfg=ssmt4_database_dev");
    }
    Ok(())
}

// 保存完整文件名用于标识迁移，版本单独保存以保证按数值排序。
type MigrationFile = (i32, String);

/// 经验证的目录快照。生成过程只依据快照，不重新枚举文件。
struct Catalog {
    release_version: i32,
    baselines: Vec<MigrationFile>,
    releases: Vec<MigrationFile>,
    development: Option<(i32, Vec<MigrationFile>)>,
}

impl Catalog {
    fn load(root: &Path, mode: Mode) -> io::Result<Self> {
        let releases = read_catalog(&root.join(RELEASES))?;
        let release_version = validate_tail(RELEASES, FIRST_BASELINE, &releases)?;
        let baselines = read_catalog(&root.join(BASELINES))?;
        validate_baselines(&baselines, &releases)?;
        let development = read_development(root, mode, release_version)?;
        Ok(Self { release_version, baselines, releases, development })
    }

    fn render_to(&self, output: &mut File) -> io::Result<()> {
        let Self { release_version, baselines, releases, development } = self;
        // 生成的路径以清单目录为准，不依赖 OUT_DIR 的位置或构建时的绝对路径。
        writeln!(output, "const RELEASE_VERSION: usize = {release_version};")?;
        writeln!(output, "const BASELINES: &[(&str, &str)] = &[")?;
        write_entries(output, BASELINES, baselines)?;
        writeln!(output, "];\nconst RELEASES: &[(&str, &str)] = &[")?;
        write_entries(output, RELEASES, releases)?;
        writeln!(output, "];")?;
        if let Some((version, files)) = development {
            writeln!(output, "#[cfg(ssmt4_database_dev)]\nconst DEVELOPMENT_VERSION: usize = {version};")?;
            writeln!(output, "#[cfg(ssmt4_database_dev)]\nconst DEVELOPMENT: &[(&str, &str)] = &[")?;
            write_entries(output, DEV, files)?;
            writeln!(output, "];")?;
        }
        Ok(())
    }
}

fn read_development(root: &Path, mode: Mode, release_version: i32) -> io::Result<Option<(i32, Vec<MigrationFile>)>> {
    match mode {
        // 普通发布构建不读取开发目录；标签构建另有发布前清理约束。
        Mode::Production => Ok(None),
        Mode::Debug => {
            let files = read_catalog(&root.join(DEV))?;
            // 开发目录为空时仍使用正式尾部，首次新版本从它的下一号开始。
            let version = validate_tail(DEV, release_version, &files)?;
            Ok(Some((version, files)))
        }
        Mode::Tagged => {
            reject_unsquashed(root)?;
            Ok(None)
        }
    }
}

fn reject_unsquashed(root: &Path) -> io::Result<()> {
    const SQUASH: &str = "发布前请将开发迁移合并为正式迁移并清空开发目录（保留 .keep）";
    // 格式无效的条目与合法的开发 SQL 都应提示同一发布清理步骤。
    let files = read_catalog(&root.join(DEV)).map_err(|error| io::Error::new(error.kind(), format!("{error}；{SQUASH}")))?;
    if !files.is_empty() {
        return Err(invalid(format!("{DEV} 仍有开发迁移；{SQUASH}")));
    }
    Ok(())
}

fn read_catalog(dir: &Path) -> io::Result<Vec<MigrationFile>> {
    if !at_path(dir, fs::symlink_metadata(dir))?.is_dir() {
        return Err(invalid(format!("{} 必须是普通目录", dir.display())));
    }
    let mut files = Vec::new();
    for entry in at_path(dir, fs::read_dir(dir))? {
        let entry = at_path(dir, entry)?;
        if let Some(file) = read_entry(&entry)? {
            files.push(file);
        }
    }
    // 文件系统不保证遍历顺序，且字典序会把 V9 排在 V10 之后。
    files.sort_unstable_by_key(|&(version, _)| version);
    Ok(files)
}

fn read_entry(entry: &DirEntry) -> io::Result<Option<MigrationFile>> {
    let bad_entry = || invalid(format!("迁移目录条目无效：{}", entry.path().display()));
    // 不跟随符号链接，构建只嵌入目录内的普通文件。
    let kind = entry.file_type().map_err(|error| path_error(&entry.path(), error))?;
    if !kind.is_file() {
        return Err(bad_entry());
    }
    let name = entry.file_name().into_string().map_err(|_| bad_entry())?;
    // Git 不保存空目录，.keep 是唯一允许但不进入清单的条目。
    if name == ".keep" {
        return Ok(None);
    }
    let version = version(&name).ok_or_else(bad_entry)?;
    Ok(Some((version, name)))
}

fn version(filename: &str) -> Option<i32> {
    let (number, name) = filename.strip_prefix('V')?.strip_suffix(".sql")?.split_once("__")?;
    // 先排除符号与前导零，再按迁移历史列所用的 i32 解析。
    if !matches!(number.as_bytes().first(), Some(b'1'..=b'9')) {
        return None;
    }
    let version = number.parse().ok()?;
    valid_description(name).then_some(version)
}

fn valid_description(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn validate_tail(dir: &str, mut previous: i32, files: &[MigrationFile]) -> io::Result<i32> {
    // 目录先按数值排序，由同一检查拒绝重号与缺号。
    for (version, name) in files {
        if previous.checked_add(1) != Some(*version) {
            return Err(invalid(format!("{dir} 迁移版本必须连续：V{previous} 后不能是 {name}")));
        }
        previous = *version;
    }
    Ok(previous)
}

fn validate_baselines(baselines: &[MigrationFile], releases: &[MigrationFile]) -> io::Result<()> {
    let replacements = match baselines {
        [(FIRST_BASELINE, name), later @ ..] if name == FIRST_BASELINE_NAME => later,
        _ => return Err(invalid(format!("{BASELINES} 必须包含 {FIRST_BASELINE_NAME}"))),
    };
    // 新基线只是同版本的建库捷径，不能替代供旧库逐个执行的正式迁移。
    let mut previous = FIRST_BASELINE;
    for anchor @ (version, name) in replacements {
        if *version <= previous || !has_distinct_release(anchor, releases) {
            return Err(invalid(format!("建库基线 {name} 必须使用唯一版本，并对应同版本、不同名的正式迁移")));
        }
        previous = *version;
    }
    Ok(())
}

fn has_distinct_release((version, name): &MigrationFile, releases: &[MigrationFile]) -> bool {
    let index = releases.binary_search_by_key(version, |&(id, _)| id);
    index.is_ok_and(|i| releases[i].1 != *name)
}

fn write_entries(output: &mut File, dir: &str, files: &[MigrationFile]) -> io::Result<()> {
    // 让编译器验证 UTF-8；迁移校验和依赖原始 SQL 字节。
    // 只有已经验证过的文件名才会插入 Rust 字符串字面量。
    for (_, name) in files {
        writeln!(output, "    ({name:?}, include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{dir}/{name}\"))),")?;
    }
    Ok(())
}

fn at_path<T>(path: &Path, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|error| path_error(path, error))
}

fn path_error(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}：{error}", path.display()))
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
#[path = "database_migrations_tests.rs"]
mod tests;
