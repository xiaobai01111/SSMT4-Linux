//! 只读本机已安装包数据库。每个来源独立失败，包名不能证明入口或 ABI 可用。
use super::{check_executable, run_command};
use crate::server::process_output;
use regex::Regex;
use std::{collections::HashSet, fs, io, path::Path, process::Command, sync::LazyLock, thread, time::Duration};

const LIMIT: usize = 1024 * 1024;
const TIMEOUT: Duration = Duration::from_millis(2500);
pub(super) type Packages = HashSet<String>;

// 第一列是安装意图，最后一列才是当前状态。描述中的缩进行不能当成独立字段。
fn deb_name(record: &str) -> Option<String> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^Package:[ \t]+([a-z0-9][a-z0-9+.-]+)[ \t]*$").expect("DEB 包名"));
    static INSTALLED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^Status:[ \t]+(?:unknown|install|hold|deinstall|purge)[ \t]+ok[ \t]+installed[ \t]*$").expect("DEB 安装状态")
    });
    if !INSTALLED.is_match(record) {
        return None;
    }
    Some(NAME.captures(record)?[1].to_owned())
}

fn deb(root: &Path, names: &mut Packages) {
    // dpkg 状态文件可能从另一安装介质恢复，兼容两种行尾。
    if let Ok(status) = fs::read_to_string(root.join("var/lib/dpkg/status")) {
        names.extend(status.replace("\r\n", "\n").split("\n\n").filter_map(deb_name));
    }
}

fn marker(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_file())
}

// ALPM 目录以版本和打包修订号结尾，包名本身可以包含连字符。
fn arch_name(entry: fs::DirEntry) -> Option<String> {
    static ENTRY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^([a-z0-9_+@][a-z0-9_.+@-]*)-[^-\s]+-[0-9]+(?:\.[0-9]+)?$").expect("ALPM 记录"));
    if !entry.file_type().ok()?.is_dir() {
        return None;
    }
    Some(ENTRY.captures(entry.file_name().to_str()?)?[1].to_owned())
}

fn pacman(root: &Path, names: &mut Packages) {
    let dir = root.join("var/lib/pacman/local");
    // 只有带版本标记的本地数据库提供证据，不遍历包缓存。
    if marker(&dir.join("ALPM_DB_VERSION"))
        && let Ok(entries) = fs::read_dir(dir)
    {
        names.extend(entries.flatten().filter_map(arch_name));
    }
}

fn rpm(root: &Path) -> Option<Command> {
    // 不要对空目录或仅有 SQLite 旁路文件的目录启动 RPM，查询可能新建数据库。
    let database = ["usr/lib/sysimage/rpm", "var/lib/rpm"]
        .map(|dir| root.join(dir))
        .into_iter()
        .find(|dir| ["rpmdb.sqlite", "Packages", "Packages.db"].iter().any(|name| marker(&dir.join(name))))?;
    let program = ["usr/bin/rpm", "bin/rpm"].map(|file| root.join(file)).into_iter().find(|file| check_executable(file).is_ok())?;
    let mut command = Command::new(program);
    // 只查询选中的一个本机库，不继承用户的配置或插件环境。
    command
        .env_clear()
        .env("HOME", "/")
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .args(["--query", "--all", "--queryformat", r"%{NAME}\n", "--dbpath"])
        .arg(database)
        .arg("--noplugins");
    Some(command)
}

fn capture(read: io::PipeReader, stop: io::PipeReader) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    process_output::drain(read, stop, |chunk| {
        let remaining = LIMIT + 1 - bytes.len();
        bytes.extend_from_slice(&chunk[..remaining.min(chunk.len())]);
    })?;
    Ok(bytes)
}

fn collect_rpm(command: &mut Command) -> io::Result<Vec<u8>> {
    let (read, write) = io::pipe()?;
    let (stop, cancel) = io::pipe()?;
    // 持续排空管道，输出超限只保留标志字节。进程退出后不等待继承描述符的后代。
    thread::scope(|scope| {
        let collector = thread::Builder::new().spawn_scoped(scope, move || capture(read, stop))?;
        let result = run_command(command, write.into(), TIMEOUT);
        drop(cancel);
        let output = collector.join().map_err(|_| io::Error::other("无法读取 RPM 回执"))??;
        if !result?.success() || output.len() > LIMIT {
            return Err(io::Error::other("RPM 查询不完整"));
        }
        Ok(output)
    })
}

fn rpm_name(name: &&str) -> bool {
    // 公钥虽然也有记录，但不是安装的软件或运行库。
    !name.is_empty() && *name != "gpg-pubkey" && name.bytes().all(|ch| ch.is_ascii_alphanumeric() || b"_.+-".contains(&ch))
}

pub(super) fn installed(root: &Path) -> Packages {
    let mut names = Packages::new();
    deb(root, &mut names);
    pacman(root, &mut names);
    // 超时、超限或退出失败时整份 RPM 回执都不可用，不能污染其他来源。
    if let Some(bytes) = rpm(root).and_then(|mut command| collect_rpm(&mut command).ok()) {
        names.extend(String::from_utf8_lossy(&bytes).lines().filter(rpm_name).map(str::to_owned));
    }
    names
}

#[cfg(test)]
mod tests;
