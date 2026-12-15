//! 只在本次运行观察组件明确重定向的文件。沿用目录句柄，不扫描目录猜测日志文件名。
mod generation;
mod outputs;
#[cfg(test)]
mod tests;
use super::{Sink, lines::Lines};
use crate::server::filesystem::{RecordNotRegular, descriptor, open_existing, open_local_file};
use generation::Generation;
use serde_json::{Value, json};
use std::{
    fs::{self, File, Metadata},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

// 比较 inode 时必须同时比较所在设备，否则不同文件系统的同号文件会被合并。
type Identity = (u64, u64);

fn identity(meta: &Metadata) -> Identity {
    (meta.dev(), meta.ino())
}

// 状态只描述失败类别，不向诊断协议泄漏路径或操作系统报错原文。
#[derive(Clone, Copy)]
enum Fault {
    Unsupported,
    Changed,
    Read,
}

impl From<io::Error> for Fault {
    fn from(error: io::Error) -> Self {
        if error.get_ref().is_some_and(|reason| reason.is::<RecordNotRegular>()) {
            return Self::Unsupported;
        }
        match error.raw_os_error() {
            Some(libc::ELOOP | libc::ENOTDIR | libc::EXDEV) => Self::Unsupported,
            _ if error.kind() == io::ErrorKind::UnexpectedEof => Self::Changed,
            _ => Self::Read,
        }
    }
}

// 已打开的目录固定读取范围，即使游戏换掉原路径，也不跨入新目录读取。
struct Location {
    directory: File,
    name: PathBuf,
}

impl Location {
    // 只观察目录项本身。链接即使指向合法名称也不能代替条件检查。
    fn id(&self) -> io::Result<Option<Identity>> {
        match fs::symlink_metadata(descriptor(&self.directory).join(&self.name)) {
            Ok(meta) => Ok(Some(identity(&meta))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn attach(&self, id: Identity) -> Result<Option<File>, Fault> {
        // O_PATH 先验类型再开读端，不会因设备、FIFO 或链接阻塞子进程输出。
        let file = open_local_file(&self.directory, self.name.as_os_str(), |meta| generation::readable(meta, false))?;
        if let Some(held) = &file
            && identity(&held.metadata()?) != id
        {
            return Err(Fault::Changed);
        }
        Ok(file)
    }
}

// 每个来源有独立的轮换状态，只有采样缓冲区和接收器按轮共享。
struct Poll<'a> {
    plan: &'a Value,
    bytes: &'a mut [u8],
    sink: &'a mut Sink,
}

struct Source {
    kind: &'static str,
    target: &'static str,
    location: Option<Location>,
    previous: Option<Identity>,
    active: Option<Generation>,
    issue: Option<Fault>,
    collected: bool,
}

impl Source {
    fn new(kind: &'static str, target: &'static str) -> Self {
        Self { kind, target, location: None, previous: None, active: None, issue: None, collected: false }
    }

    fn failed(&mut self, error: Fault, sink: &mut Sink) {
        self.issue = Some(error);
        sink.gap();
    }

    // 行尾和堆栈在文件交接前结算，随后由 File 的所有权释放句柄。
    fn retire(&mut self, sink: &mut Sink) {
        if let Some(mut active) = self.active.take() {
            active.lines.finish(sink);
        }
    }

    // 先记录启动前的 inode，再尝试读取末尾锚点。第一次打开失败也不能回读先前正文。
    fn observe(&mut self, path: &Path, poll: &mut Poll) -> Result<(), Fault> {
        let directory = open_existing(path.parent().ok_or(Fault::Unsupported)?)?;
        let name = PathBuf::from(path.file_name().ok_or(Fault::Unsupported)?);
        let location = Location { directory, name };
        self.previous = location.id()?;
        self.location = Some(location);
        if let Some(id) = self.previous {
            self.attach(id, poll)?;
        }
        Ok(())
    }

    fn attach(&mut self, id: Identity, poll: &mut Poll) -> Result<(), Fault> {
        let Some(location) = &self.location else { return Ok(()) };
        if let Some(file) = location.attach(id)? {
            self.active = Some(Generation::new(file, self, poll)?);
        }
        Ok(())
    }

    // 采集失败不影响游戏进程或其他可读来源。
    fn drain(&mut self, retired: bool, poll: &mut Poll) {
        let Some(active) = &mut self.active else { return };
        // 即使文件这一轮没有增长，也需要发布等待超时的末尾记录。
        let result = active.drain(retired, poll);
        active.lines.flush_due(poll.sink);
        match result {
            Ok(collected) => self.collected |= collected,
            Err(error) => self.failed(error, poll.sink),
        }
    }

    fn sample(&mut self, poll: &mut Poll) -> Result<(), Fault> {
        let Some(location) = &self.location else { return Ok(()) };
        let current = location.id()?;
        if let Some(active) = &self.active {
            let rotated = current.is_some_and(|id| active.id != id);
            // 改名后先排空旧句柄。新文件尚未出现时继续保留旧句柄，以接收延迟写入。
            self.drain(rotated || current.is_none(), poll);
            if !rotated {
                return Ok(());
            }
            self.retire(poll.sink);
        }
        if let Some(id) = current {
            self.attach(id, poll)?;
            self.drain(false, poll);
        }
        Ok(())
    }

    fn state(&self) -> &'static str {
        // 记录的是可核验的采集结果。即使某轮成功也不能抹去先前确认的缺口。
        match self.issue {
            Some(Fault::Unsupported) => "unsupportedPath",
            Some(Fault::Changed) => "generationUnknown",
            Some(Fault::Read) => "readFailed",
            None if self.collected => "collected",
            None => "notGenerated",
        }
    }
}

pub(super) struct Files {
    sources: Vec<Source>,
    plan: Value,
    bytes: Box<[u8]>,
}

impl Files {
    pub(super) fn open(plan: &Value, sink: &mut Sink) -> Self {
        // 启动前只读取锚点，首次采样必须等待子进程真正运行。
        let sources = outputs::configured(&mut Poll { plan, bytes: &mut [], sink });
        // 禁用重定向时，既不分配采集区，也不长期保留用于比对的启动参数。
        if sources.is_empty() {
            return Self { sources, plan: Value::Null, bytes: Box::default() };
        }
        // 只保留 Proton 对照所需的三项，文件轮换时不长期复制整份环境。
        let header = super::lines::header_plan(plan);
        Self { sources, plan: header, bytes: vec![0; 64 * 1024].into_boxed_slice() }
    }

    pub(super) fn poll(&mut self, sink: &mut Sink) {
        // 同步采样共用一个缓冲区，不允许慢盘造成读取请求积压。
        let mut poll = Poll { plan: &self.plan, bytes: &mut self.bytes, sink };
        for source in &mut self.sources {
            if let Err(error) = source.sample(&mut poll) {
                source.failed(error, poll.sink);
            }
        }
    }

    pub(super) fn finish(mut self, sink: &mut Sink) -> Value {
        // 进程退出前可能在两轮计时之间最后一次刷新文件。
        self.poll(sink);
        let mut states = json!({});
        for mut source in self.sources {
            source.retire(sink);
            states[source.kind] = json!(source.state());
        }
        states
    }
}
