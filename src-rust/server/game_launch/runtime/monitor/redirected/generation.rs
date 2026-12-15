//! 单个已固定的日志文件。观察到换文件或归零才能把开头解释为本次 Proton 头部。
use super::*;
use std::os::unix::fs::FileExt;

// 只在排空已固定的旧句柄时接受 0 个链接。多个链接可能属于另一份用户文件。
pub(super) fn readable(meta: &Metadata, retired: bool) -> io::Result<()> {
    let links = meta.nlink() == 1 || (retired && meta.nlink() == 0);
    let owner = meta.uid() == rustix::process::getuid().as_raw();
    if !meta.is_file() || !links || !owner || meta.len() > 9_007_199_254_740_991 {
        return Err(io::Error::other(RecordNotRegular));
    }
    Ok(())
}

// 对照以同一次元数据查询取得的大小和纳秒修改时间。
struct Checkpoint {
    size: u64,
    modified: (i64, i64),
    tail: Vec<u8>,
}

fn modified(meta: &Metadata) -> (i64, i64) {
    (meta.mtime(), meta.mtime_nsec())
}

impl Checkpoint {
    fn read(file: &File, meta: &Metadata) -> io::Result<Self> {
        // 锚点只记录末尾 64 字节，同时用于判定旧文件最后一行是否完整。
        let size = meta.len();
        let length = size.min(64);
        let mut tail = vec![0; length as usize];
        file.read_exact_at(&mut tail, size - length)?;
        Ok(Self { size, modified: modified(meta), tail })
    }

    // 已有日志只在原追加边界上重新取样，不从零开始扫描。
    fn agrees(&self, file: &File) -> io::Result<bool> {
        let mut scratch = [0; 64];
        let bytes = &mut scratch[..self.tail.len()];
        file.read_exact_at(bytes, self.size - bytes.len() as u64)?;
        Ok(bytes == self.tail)
    }

    fn confirm(&self, file: &File, retired: bool) -> Result<(), Fault> {
        let now = file.metadata()?;
        readable(&now, retired)?;
        if now.len() < self.size {
            return Err(Fault::Changed);
        }
        // 读取期间的继续追加留到下一轮，但不得将覆盖产生的片段传进分行器。
        if modified(&now) != self.modified && (now.len() == self.size || !self.agrees(file)?) {
            return Err(Fault::Changed);
        }
        Ok(())
    }
}

// 已知的新边界允许后续正常追加，和采样过程中发生截断的处理不同。
enum Sample {
    Unchanged,
    NewBytes,
    NewBoundary,
}

// 文件句柄与其分行状态共同存活，内容永远只读。
pub(super) struct Generation {
    pub(super) id: Identity,
    pub(super) lines: Lines,
    file: File,
    target: &'static str,
    before: Option<Checkpoint>,
    fresh: bool,
    uncertain: bool,
}

fn lines(target: &str, plan: &Value) -> Lines {
    if target == "runtime.proton" { Lines::proton(plan) } else { Lines::new(target) }
}

impl Generation {
    pub(super) fn new(file: File, source: &Source, poll: &mut Poll) -> Result<Self, Fault> {
        let meta = file.metadata()?;
        readable(&meta, false)?;
        let id = identity(&meta);
        let target = source.target;
        let mut lines = lines(target, poll.plan);
        let existing = source.previous == Some(id) && meta.len() != 0;
        let before = if existing {
            let old = Checkpoint::read(&file, &meta)?;
            // 已有文件只读新增行，尾行不完整时还需跳过追加的第一段。
            lines.skip(old.tail.ends_with(b"\n"), poll.sink);
            Some(old)
        } else {
            None
        };
        Ok(Self { file, id, target, lines, before, fresh: !existing, uncertain: false })
    }

    // 未读取内容的空文件不应在每轮重建头部解析器。
    fn reset(&mut self, plan: &Value, sink: &mut Sink) {
        if self.before.is_some() || self.uncertain {
            self.lines.finish(sink);
            self.lines = lines(self.target, plan);
            self.before = None;
            self.uncertain = false;
            self.fresh = true;
        }
    }

    // 已知读取被中断后，原有尾部一致也不能推断中间没有变化。
    fn append_boundary(&self, after: &Checkpoint) -> io::Result<bool> {
        if self.uncertain {
            return Ok(false);
        }
        let Some(old) = &self.before else { return Ok(true) };
        Ok(after.size > old.size && old.agrees(&self.file)?)
    }

    fn append(&mut self, after: &Checkpoint, retired: bool, poll: &mut Poll) -> Result<(), Fault> {
        let bytes = &mut *poll.bytes;
        let sink = &mut *poll.sink;
        let offset = self.before.as_ref().map_or(0, |before| before.size);
        let available = after.size - offset;
        let overflow = available > bytes.len() as u64;
        // 只有首次世代保留开头预算。头尾合计不超过一次采样的容量。
        let head_len = if self.fresh && overflow { (bytes.len() as u64 / 2).saturating_sub(offset) } else { 0 };
        let total = available.min(bytes.len() as u64) as usize;
        let (head, tail) = bytes[..total].split_at_mut(head_len as usize);
        self.file.read_exact_at(head, offset)?;
        self.file.read_exact_at(tail, after.size - tail.len() as u64)?;
        after.confirm(&self.file, retired)?;
        // 跳过中间任意字节区间无法换算成丢弃行数，只通知接收器存在缺口。
        if overflow {
            self.lines.chunk(head, sink);
            self.lines.skip(false, sink);
            sink.gap();
            self.fresh = false;
        }
        self.lines.chunk(tail, sink);
        Ok(())
    }

    fn sample(&mut self, retired: bool, poll: &mut Poll) -> Result<Sample, Fault> {
        let meta = self.file.metadata()?;
        readable(&meta, retired)?;
        if meta.len() == 0 {
            self.reset(poll.plan, poll.sink);
            return Ok(Sample::Unchanged);
        }
        // 正常轮询只比较元数据；确定发生变化才读取文件。
        let same = self.before.as_ref().is_some_and(|old| old.size == meta.len() && old.modified == modified(&meta));
        if same && !self.uncertain {
            return Ok(Sample::Unchanged);
        }
        let after = Checkpoint::read(&self.file, &meta)?;
        if !self.append_boundary(&after)? {
            // 无法证明原边界时只记下新锚点，之后的完整追加仍可继续采集。
            self.lines.skip(after.tail.ends_with(b"\n"), poll.sink);
            self.before = Some(after);
            self.fresh = false;
            self.uncertain = false;
            return Ok(Sample::NewBoundary);
        }
        self.append(&after, retired, poll)?;
        self.before = Some(after);
        Ok(Sample::NewBytes)
    }

    pub(super) fn drain(&mut self, retired: bool, poll: &mut Poll) -> Result<bool, Fault> {
        match self.sample(retired, poll) {
            Ok(Sample::NewBytes) => Ok(true),
            Ok(Sample::Unchanged) => Ok(false),
            Ok(Sample::NewBoundary) => Err(Fault::Changed),
            // 读取期间被截断，下一轮也不得把半行接到旧正文上。
            Err(Fault::Changed) => {
                self.uncertain = true;
                self.lines.skip(false, poll.sink);
                Err(Fault::Changed)
            }
            Err(error) => Err(error),
        }
    }
}
