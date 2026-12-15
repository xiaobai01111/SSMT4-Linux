//! 本地开发来源只访问给定仓库已提交的普通资源文件，读取期间不访问工作树或网络。

use super::manifest::{FULL_LIMIT, HEADER_LIMIT, INDEX, child_id};
use process::{ReadMode, capture};
use rustix::fs::{Access, AtFlags, CWD, accessat};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

mod process;
mod stderr;
#[cfg(test)]
mod tests;

// 每条 Git 命令使用独立短时限，局部故障不会长期占住资源更新锁。
const TIMEOUT: Duration = Duration::from_secs(5);
// 对象查询仅应返回 ID、普通文件树条目或对象类型。
const OBJECT_QUERY_LIMIT: usize = 512;

/// 调用者先探测版本，确认需要升级后再读取同一候选文件的完整内容。
pub(super) trait Source {
    // 固定提交的对象标识允许逐文件复用本机原文，普通清单来源默认不参与。
    fn runtime_object(&self, _path: &str) -> io::Result<Option<String>> {
        Ok(None)
    }
    fn read_runtime(&self, _path: &str, _limit: usize) -> io::Result<Vec<u8>> {
        Err(invalid("此来源未授权读取运行声明"))
    }
    fn discover_files(&self) -> io::Result<Vec<String>> {
        Err(io::Error::other("此来源未提供固定提交的文件树"))
    }
    fn discover_games(&self) -> io::Result<Vec<String>> {
        Ok(Vec::new())
    }
    fn read_game(&self, _path: &str, _limit: usize) -> io::Result<Vec<u8>> {
        Err(io::Error::other("此来源未提供游戏包数据"))
    }
    fn read_header_3_lines(&self, path: &str) -> io::Result<Vec<u8>>;
    fn read_full_file(&self, path: &str) -> io::Result<Vec<u8>>;
}

/// 固定的完整对象 ID 不会随分支、暂存区或工作树改变。
pub(super) struct GitSource {
    program: PathBuf,
    repository: PathBuf,
    commit: String,
}

impl GitSource {
    // 回执使用已经解析的完整对象 ID，分支移动不会改变本轮更新的来源说明。
    pub(super) fn commit_id(&self) -> &str {
        &self.commit
    }

    pub(super) fn pin(repo: &Path, reference: &str) -> io::Result<Self> {
        validate_reference(reference)?;
        let root = fs::canonicalize(repo)?;
        let work_tree = root.join(".git");
        // 明确指定 Git 目录，避免传入普通目录时 Git 向上搜索并读到另一个仓库。
        let repository = if work_tree.try_exists()? { work_tree } else { root };
        let program = git_program()?;
        let revision = format!("{reference}^{{commit}}");
        let mut command = git_command(&program, &repository);
        command.args(["rev-parse", "--verify", "--end-of-options", &revision]);
        let output = capture(&mut command, ReadMode::Whole(OBJECT_QUERY_LIMIT), TIMEOUT)
            .map_err(|error| io::Error::new(error.kind(), format!("解析 Git 引用 {reference} 失败: {error}")))?;
        let commit = parse_id(output.strip_suffix(b"\n").unwrap_or(&output))?.to_owned();
        Ok(Self { program, repository, commit })
    }

    fn entry(&self, path: &str) -> io::Result<Vec<u8>> {
        let mut command = git_command(&self.program, &self.repository);
        command.args(["ls-tree", "--full-tree", "-z", &self.commit, "--", path]);
        capture(&mut command, ReadMode::Whole(OBJECT_QUERY_LIMIT), TIMEOUT)
    }

    fn blob(&self, path: &str) -> io::Result<String> {
        let record = self.entry(path)?;
        // Git 中符号链接也属于 blob，但树条目模式不同，须与目录及子模块一并排除。
        let object = regular_blob(&record, path)?;
        let mut command = git_command(&self.program, &self.repository);
        command.args(["cat-file", "-t", object]);
        // 树条目的类型由其模式推定，另外检查对象本身的类型。
        let actual = capture(&mut command, ReadMode::Whole(OBJECT_QUERY_LIMIT), TIMEOUT)?;
        if actual != b"blob\n" {
            return Err(invalid("Git 对象类型与普通文件条目不一致"));
        }
        Ok(object.to_owned())
    }

    fn load(&self, path: &str, mode: ReadMode) -> io::Result<Vec<u8>> {
        // 账本与程序更新源均位于路径白名单之外。
        if path != INDEX && !super::game::remote_path(path) && !super::runtime::remote_path(path) {
            child_id(path)?;
        }
        let result = self.blob(path).and_then(|object| {
            let mut command = git_command(&self.program, &self.repository);
            // 读原始 blob，不使用会执行转换或依赖工作树的命令选项。
            command.args(["cat-file", "blob", &object]);
            capture(&mut command, mode, TIMEOUT)
        });
        result.map_err(|error| io::Error::new(error.kind(), format!("读取 Git 清单 {path} 失败: {error}")))
    }
}

impl GitSource {
    fn runtime_file(&self, path: &str) -> io::Result<Option<String>> {
        // Git 不会向下遍历链接和子模块。逐级检查，避免把这种缺件误判成未发布。
        for directory in super::runtime::parent_paths(path) {
            let record = self.entry(directory)?;
            if !record.is_empty() && !record.starts_with(b"040000 tree ") {
                return Err(invalid("Runtime 控制路径的父条目不是 Git 目录"));
            }
        }
        match self.blob(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            result => result.map(Some),
        }
    }

    fn tree_paths(&self) -> io::Result<Vec<String>> {
        let mut command = git_command(&self.program, &self.repository);
        command.args(["ls-tree", "-rz", "--full-tree", &self.commit]);
        let tree = capture(&mut command, ReadMode::Whole(16 * FULL_LIMIT), TIMEOUT)?;
        // NUL 分隔记录，不把带空格或换行的其他文件误作清单。
        let paths = tree.split(|b| *b == 0).filter_map(|line| {
            let row = str::from_utf8(line).ok()?;
            let (meta, path) = row.split_once('\t')?;
            (meta.starts_with("100644 blob ") || meta.starts_with("100755 blob ")).then_some(path)
        });
        Ok(paths.map(str::to_owned).collect())
    }
}

impl Source for GitSource {
    fn runtime_object(&self, path: &str) -> io::Result<Option<String>> {
        if !super::runtime::remote_path(path) {
            return Err(invalid("Runtime 数据路径无效"));
        }
        self.runtime_file(path)
    }

    fn read_runtime(&self, path: &str, limit: usize) -> io::Result<Vec<u8>> {
        // 显式本地导入只读取调用者确认的提交，并继续检查索引及模块原文。
        if !super::runtime::remote_path(path) {
            return Err(invalid("Runtime 数据路径无效"));
        }
        self.load(path, ReadMode::Whole(limit))
    }

    fn discover_files(&self) -> io::Result<Vec<String>> {
        Ok(super::manifest::discovered(self.tree_paths()?.iter().map(String::as_str)))
    }

    fn discover_games(&self) -> io::Result<Vec<String>> {
        // 只有约定位置的交付描述符才能声明游戏包，忽略脚本目录里的同名文件。
        Ok(self.tree_paths()?.iter().filter_map(|p| super::game::package_folder(p)).collect())
    }

    fn read_game(&self, path: &str, limit: usize) -> io::Result<Vec<u8>> {
        if !super::game::remote_path(path) {
            return Err(invalid("游戏数据路径无效"));
        }
        self.load(path, ReadMode::Whole(limit))
    }

    fn read_header_3_lines(&self, path: &str) -> io::Result<Vec<u8>> {
        self.load(path, ReadMode::Header(HEADER_LIMIT))
    }

    fn read_full_file(&self, path: &str) -> io::Result<Vec<u8>> {
        self.load(path, ReadMode::Whole(FULL_LIMIT))
    }
}

fn git_program() -> io::Result<PathBuf> {
    let installed = ["/usr/bin/git", "/bin/git", "/run/current-system/sw/bin/git"].into_iter().map(PathBuf::from);
    let search_path = env::var_os("PATH").unwrap_or_default();
    // 系统位置优先。自定义路径须为绝对目录，避免仓库内的同名文件参与查找。
    let custom = env::split_paths(&search_path).filter(|dir| dir.is_absolute()).map(|dir| dir.join("git"));
    installed.chain(custom).find(|file| executable(file)).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "未找到可用的 Git"))
}

fn executable(file: &Path) -> bool {
    // 权限按当前进程的有效身份及 ACL 检查。
    file.is_file() && accessat(CWD, file, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
}

fn validate_reference(reference: &str) -> io::Result<()> {
    // 只接受字面引用或十六进制对象 ID。由本模块附加提交类型限定。
    let literal = reference.len() <= 255
        && !reference.starts_with('-')
        && !reference.ends_with('.')
        && reference != "@"
        && reference.split('/').all(reference_component);
    if !literal {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Git 引用格式无效"));
    }
    Ok(())
}

fn reference_component(part: &str) -> bool {
    // Git 接受 UTF-8 字节，限制选项、修订表达式、路径后缀及空名称层级。
    let forbidden = ["..", "@{"];
    !part.is_empty()
        && !part.starts_with('.')
        && !part.ends_with(".lock")
        && !forbidden.iter().any(|marker| part.contains(marker))
        && part.bytes().all(reference_byte)
}

fn reference_byte(byte: u8) -> bool {
    // 这些 ASCII 字节在字面 Git 引用中非法，非 ASCII 字节已经过 Rust 字符串验证。
    byte > b' ' && byte != 127 && !b"~^:?*[\\".contains(&byte)
}

fn git_command(program: &Path, repository: &Path) -> Command {
    let mut command = Command::new(program);
    // 清除调用者的 Git 覆盖项，禁用替换对象与缺失对象的按需拉取。
    command
        .env_clear()
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(["--no-pager", "--no-replace-objects", "--literal-pathspecs", "--git-dir"])
        .arg(repository);
    command
}

// 固定 ID 来源于成功完成的 Git 元数据查询，而非仓库工作区内容。
fn parse_id(bytes: &[u8]) -> io::Result<&str> {
    // SHA-1 和 SHA-256 仓库有不同的完整 ID 长度，两者都接受。
    let id = str::from_utf8(bytes).map_err(|_| invalid("Git 对象 ID 编码无效"))?;
    if matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(id);
    }
    Err(invalid("Git 返回的对象 ID 格式无效"))
}

fn regular_blob<'a>(record: &'a [u8], path: &str) -> io::Result<&'a str> {
    if record.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "提交中没有该条目"));
    }
    // NUL 分隔保留字面路径，核对确切条目后才允许按对象 ID 打开。
    let suffix = format!("\t{path}\0");
    let oid = record
        .strip_suffix(suffix.as_bytes())
        .and_then(|entry| entry.strip_prefix(b"100644 blob ").or_else(|| entry.strip_prefix(b"100755 blob ")))
        .ok_or_else(|| invalid("Git 树条目不是普通文件"))?;
    parse_id(oid)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
