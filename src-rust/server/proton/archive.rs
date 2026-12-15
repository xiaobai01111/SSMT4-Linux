//! 解包在同卷私有目录中进行，只有可运行的完整目录可通过一次改名发布。

use super::{
    catalog::Release,
    jobs::publication,
    kind::{Archive, Kind},
    library::{Library, Receipt, runnable},
};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, ChildStderr, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::Duration,
};

/// 归档通过已验证的只读句柄传递，解包器不会按旧路径重新打开内容。
pub(super) fn unpack(archive: File, stage: &Path, processed: &mut dyn FnMut(u64, Option<u64>)) -> io::Result<()> {
    // libarchive 默认阻止上级路径和穿过符号链接写文件。保留 Proton 自带的链接和执行位。
    let mut command = Command::new("bsdtar");
    crate::stop_with_parent(&mut command);
    let mut child = command
        .args(["-xv", "--no-same-owner", "--no-same-permissions", "--no-acls", "--no-xattrs", "--no-fflags", "-f", "-"])
        .current_dir(stage)
        .stdin(archive)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| io::Error::new(e.kind(), format!("无法启动 bsdtar 解压安装包：{e}")))?;
    let stderr = child.stderr.take().expect("解包子进程的标准错误已配置管道");
    let count = AtomicU64::new(0);
    thread::scope(|scope| {
        // 独立排空输出，读快照的窗口是否存在不影响子进程推进。
        let drain = scope.spawn(|| count_entries(stderr, &count));
        let status = wait_for_unpack(&child, &count, processed);
        // 子进程退出时管道里仍可能留有完整记录，最后一次快照要等待读取端结束。
        drain.join().map_err(|_| io::Error::other("解包进度读取线程异常退出"))??;
        processed(count.load(Ordering::Relaxed), child_writes(&child));
        let exit = child.wait()?;
        status?;
        exit.success().then_some(()).ok_or_else(|| io::Error::other("解压失败，请检查安装包和磁盘空间"))
    })
}

fn wait_for_unpack(child: &Child, count: &AtomicU64, processed: &mut dyn FnMut(u64, Option<u64>)) -> io::Result<()> {
    use rustix::{
        io::retry_on_intr,
        process::{Pid, WaitId, WaitIdOptions, waitid},
    };
    let pid = Pid::from_child(child);
    let flags = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    // 保留退出状态直至读取最终 I/O 计数，短包也能在 /proc 条目消失前计量。
    while retry_on_intr(|| waitid(WaitId::Pid(pid), flags))?.is_none() {
        processed(count.load(Ordering::Relaxed), child_writes(child));
        thread::sleep(Duration::from_millis(350));
    }
    Ok(())
}

// 只统计解包子进程本身。内核不公开计数时，界面显示未知。
fn child_writes(child: &Child) -> Option<u64> {
    let data = fs::read_to_string(format!("/proc/{}/io", child.id())).ok()?;
    let field = data.lines().find_map(|line| line.strip_prefix("write_bytes: "))?;
    field.trim().parse::<u64>().ok()
}

/// 只记住行首两个字节；即使遇到没有换行的超长诊断也不会扩大缓冲。
#[derive(Default)]
struct Entries {
    prefix: [u8; 2],
    used: usize,
    total: u64,
}

impl Entries {
    fn consume(&mut self, chunk: &[u8]) {
        for part in chunk.split_inclusive(|&byte| byte == b'\n') {
            let take = (2 - self.used).min(part.len());
            self.prefix[self.used..self.used + take].copy_from_slice(&part[..take]);
            self.used += take;
            if part.ends_with(b"\n") {
                // bsdtar 在单项提取返回后换行；整包是否成功仍看退出码。
                self.total += u64::from(self.used == 2 && self.prefix == *b"x ");
                self.used = 0;
            }
        }
    }
}

fn count_entries(mut stderr: ChildStderr, count: &AtomicU64) -> io::Result<()> {
    let mut entries = Entries::default();
    let mut buffer = [0; 8192];
    loop {
        let size = match stderr.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if size == 0 {
            return Ok(());
        }
        entries.consume(&buffer[..size]);
        // 只跨线程传递累计值；每行路径既不入库也不交给客户端。
        count.store(entries.total, Ordering::Relaxed);
    }
}

/// 只可能返回传入的暂存根或它的一个真实直接子目录，保留调用方固定的 FD 路径。
pub(super) fn payload_root(kind: Kind, stage: &Path) -> io::Result<PathBuf> {
    if unique_root(kind, stage)? {
        return Ok(stage.to_owned());
    }
    let mut items = fs::read_dir(stage)?;
    // 不能因发现一个有效包装目录就丢弃并列的资源、文档或另一个候选。
    if let Some(entry) = items.next().transpose()?
        && items.next().transpose()?.is_none()
        && wrapper_candidate(kind, &entry)?
    {
        let path = entry.path();
        if unique_root(kind, &path)? {
            return Ok(path);
        }
    }
    Err(io::Error::other(format!("安装包缺少唯一有效的 {} 资源根", kind.label())))
}

fn unique_root(kind: Kind, root: &Path) -> io::Result<bool> {
    if !valid_root(kind, root)? {
        return Ok(false);
    }
    // 在选中的层级核实没有独立的第二套负载，判断不依赖目录枚举顺序。
    for entry in fs::read_dir(root)? {
        if competing_root(kind, root, entry?)? {
            return Err(io::Error::other(format!("安装包含多个独立的 {} 资源根", kind.label())));
        }
    }
    Ok(true)
}

fn competing_root(kind: Kind, stage: &Path, entry: fs::DirEntry) -> io::Result<bool> {
    if !wrapper_candidate(kind, &entry)? {
        return Ok(false);
    }
    let folder = entry.path();
    if !valid_root(kind, &folder)? {
        return Ok(false);
    }
    // 平铺入口可以链接到子目录中的同一程序。
    let Some(name) = kind.executable() else { return Ok(true) };
    Ok(stage.join(name).canonicalize()? != folder.join(name).canonicalize()?)
}

// 固有的架构目录即使是唯一顶层项也不剥离，用户部署时仍应能选择架构。
fn wrapper_candidate(kind: Kind, entry: &fs::DirEntry) -> io::Result<bool> {
    let name = entry.file_name();
    let container = match kind.archive() {
        Archive::Executable { .. } => false,
        Archive::WindowsLibraries { architectures, build, .. } => {
            runtime_branch(&name, architectures) || build.as_ref().is_some_and(|dir| name == dir.as_str())
        }
    };
    Ok(entry.file_type()?.is_dir() && !container)
}

fn valid_root(kind: Kind, folder: &Path) -> io::Result<bool> {
    match kind.archive() {
        Archive::Executable { entry, .. } => {
            // 允许同树相对链接，不为指向系统程序的入口签发收据。
            Ok(runnable(kind, folder) && folder.join(entry).canonicalize()?.starts_with(folder.canonicalize()?))
        }
        Archive::WindowsLibraries { files, architectures, build, .. } => graphics_root(folder, (files, architectures), build.as_deref()),
    }
}

impl Library {
    /// worker 已提交 publishing；此后每个错误都要保留旧安装和实际失败原因。
    pub(super) fn publish(&self, stage: &super::stage::Stage<'_>, release: &Release, job: i64) -> io::Result<()> {
        let info = &release.info;
        // 收据保留冻结的来源显示名和附件架构；上游以后改名，不改变这次发布的归属。
        // 旧任务缺少可靠的来源或架构时保留空值，不从解出的某个 DLL 猜测。
        let receipt = Receipt {
            id: info.id.clone(),
            version: info.version.clone(),
            family: info.source.clone(),
            family_id: info.family_id.clone(),
            arch: (!info.arch.is_empty()).then(|| info.arch.clone()),
            install_job: Some(job),
            published: None,
        };
        publication::install(self, stage, &receipt)
    }
}

fn runtime_branch(name: &std::ffi::OsStr, architectures: &[String]) -> bool {
    architectures.iter().any(|branch| name.eq_ignore_ascii_case(branch))
}

fn graphics_root(folder: &Path, layout: (&[String], &[String]), build: Option<&str>) -> io::Result<bool> {
    for item in fs::read_dir(folder)? {
        let entry = item?;
        let ty = entry.file_type()?;
        if ty.is_file() && entry_dll(&entry, layout.0)? {
            return Ok(true);
        }
        if ty.is_dir() && runtime_files(&entry, layout, build)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn runtime_files(entry: &fs::DirEntry, (expected, architectures): (&[String], &[String]), build: Option<&str>) -> io::Result<bool> {
    // 一层构建目录不能授权任意深度的递归。
    let name = entry.file_name();
    if build.is_some_and(|dir| name == dir) {
        return graphics_root(&entry.path(), (expected, architectures), None);
    }
    if !runtime_branch(&name, architectures) {
        return Ok(false);
    }
    for item in fs::read_dir(entry.path())? {
        let item = item?;
        if item.file_type()?.is_file() && entry_dll(&item, expected)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn entry_dll(entry: &fs::DirEntry, expected: &[String]) -> io::Result<bool> {
    // Linux 包中同名项可能大小写不同，比较原始文件名而非改写安装后的拼写。
    let name = entry.file_name();
    if !expected.iter().any(|dll| name.eq_ignore_ascii_case(dll)) {
        return Ok(false);
    }
    use rustix::fs::{Mode, OFlags, open};
    // 读取时仍拒绝链接；即便同名项被替换成 FIFO，也不能挂住分类过程。
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = File::from(open(entry.path(), flags, Mode::empty())?);
    pe_dll(&file)
}

// 仅按 DOS 指针读取 PE 签名和 COFF 特征；绝不加载 DLL，也不按不可信偏移分配内存。
fn pe_dll(file: &File) -> io::Result<bool> {
    use std::os::unix::fs::FileExt;
    let meta = file.metadata()?;
    // DOS 头为固定 64 字节，最后四个字节是指向 PE 签名的文件内偏移。
    let mut dos = [0; 64];
    if !meta.is_file() || meta.len() < dos.len() as u64 {
        return Ok(false);
    }
    file.read_exact_at(&mut dos, 0)?;
    let offset = u64::from(u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]));
    // COFF 特征位在签名之后的第 18 字节，必须连同它一起落在文件范围内。
    let mut header = [0; 24];
    if &dos[..2] != b"MZ" || offset < 64 || offset + header.len() as u64 > meta.len() {
        return Ok(false);
    }
    file.read_exact_at(&mut header, offset)?;
    let flags = u16::from_le_bytes([header[22], header[23]]);
    Ok(&header[..4] == b"PE\0\0" && flags & 0x2000 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    // 只构造资格判定需要的固定头；这不是可加载、可执行的程序。
    fn dll_header() -> [u8; 88] {
        let mut header = [0; 88];
        header[..2].copy_from_slice(b"MZ");
        header[60] = 64;
        header[64..68].copy_from_slice(b"PE\0\0");
        // IMAGE_FILE_DLL 为 0x2000，特征字以小端序写在 COFF 头的末尾。
        header[87] = 0x20;
        header
    }

    fn fixture(path: &Path, header: &[u8]) -> io::Result<()> {
        let written = fs::write(path, header);
        written.map_err(|e| io::Error::new(e.kind(), format!("写入样本 {}：{e}", path.display())))
    }

    #[test]
    fn wrapped_build_preserves_the_release_root_and_rejects_a_second_copy() -> io::Result<()> {
        let kind = Kind::resolve("dxvk")?;
        let stage = tempdir()?;
        let wrapper = stage.path().join("sarek");
        let arch = wrapper.join("build/x32");
        fs::create_dir_all(&arch)?;
        fixture(&arch.join("ddraw.dll"), &dll_header())?;
        assert_eq!(payload_root(kind, stage.path())?, wrapper);
        // 并列的独立版本即使同样有效也不能随机二选一。
        fs::create_dir(wrapper.join("other"))?;
        fixture(&wrapper.join("other/dxgi.dll"), &dll_header())?;
        assert!(payload_root(kind, stage.path()).is_err());
        Ok(())
    }

    #[test]
    fn dll_name_does_not_authorize_an_external_link_an_exe_or_a_bad_offset() -> io::Result<()> {
        let kind = Kind::resolve("vkd3d")?;
        let stage = tempdir()?;
        let outside = tempdir()?;
        let entry = stage.path().join("d3d12.dll");
        fixture(&outside.path().join("x.dll"), &dll_header())?;
        // 链接目标本身含有效 PE 头，因此这里验证的是归属边界而非内容损坏。
        symlink(outside.path().join("x.dll"), &entry)?;
        assert!(payload_root(kind, stage.path()).is_err());
        fs::remove_file(&entry)?;
        // EXE 和越界偏移都不能变成有效入口，拒绝时不修改包内容。
        let mut bytes = dll_header();
        bytes[87] = 0;
        fixture(&entry, &bytes)?;
        assert!(payload_root(kind, stage.path()).is_err());
        bytes[87] = 0x20;
        bytes[63] = 0xff;
        fixture(&entry, &bytes)?;
        assert!(payload_root(kind, stage.path()).is_err());
        Ok(())
    }
}
