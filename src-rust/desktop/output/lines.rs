//! 字节流中既有被拆成多次 write 的 UTF-8 字符，也有控制台按缩进输出的多行错误。

use super::{ChildOutput, diagnostic};
use ssmt4_linux::logging::{Event, Level};

// 逻辑记录采用与页面事件相同的大小上限，超限后省略整段。
const MAX_BYTES: usize = 64 * 1024;
const OMITTED: &str = "子进程输出超过长度限制，已省略整条内容";

pub(super) struct Lines<'a> {
    source: ChildOutput<'a>,
    // 来源流独立于第三方声明的等级，未知等级不得默认为错误。
    channel: &'static str,
    bytes: Vec<u8>,
    oversized: bool,
    awaiting_auth_code: bool,
    event: Option<Event>,
}

impl<'a> Lines<'a> {
    pub(super) fn new(source: ChildOutput<'a>, channel: &'static str) -> Self {
        Self { source, channel, bytes: Vec::new(), oversized: false, awaiting_auth_code: false, event: None }
    }

    pub(super) fn pending(&self) -> bool {
        // 只有完整首行才启动等待续行的计时器，分段传送的 UTF-8 保留在 bytes 中。
        self.event.is_some()
    }

    pub(super) fn collect(&mut self, bytes: &[u8]) {
        for part in bytes.split_inclusive(|b| matches!(b, b'\n' | b'\r')) {
            // 非交互日志通常以 LF 结尾。有些进度条仍会以 CR 刷新同一行。
            let data = part.strip_suffix(b"\n").or_else(|| part.strip_suffix(b"\r")).unwrap_or(part);
            self.oversized |= self.bytes.len() + data.len() > MAX_BYTES;
            if !self.oversized {
                self.bytes.extend_from_slice(data);
            }
            if part.len() != data.len() {
                self.end_line();
            }
        }
    }

    fn end_line(&mut self) {
        let mut bytes = std::mem::take(&mut self.bytes);
        // 在整行边界解码，判断等级前先移除控制序列。
        let utf8 = String::from_utf8_lossy(&bytes);
        let text = diagnostic::plain(&utf8);
        if !text.trim().is_empty() || self.oversized {
            self.push_line(&text);
        }
        bytes.clear();
        self.bytes = bytes;
        self.oversized = false;
    }

    fn push_line(&mut self, text: &str) {
        let trimmed = text.trim();
        if self.source.module == "nuxt" && self.emit_devtools_auth(trimmed) {
            return;
        }
        let marked = diagnostic::severity(trimmed);
        let continuation = text.starts_with(char::is_whitespace) && marked.is_none();
        if let Some(event) = self.event.as_mut().filter(|_| continuation) {
            // 续行仍属于同一字段；单行转义由统一写入器负责。
            let detail = event.cause.as_mut().unwrap_or(&mut event.message);
            append_detail(detail, text, self.oversized);
            return;
        }
        self.flush();
        let level = marked.unwrap_or(Level::Unknown);
        // CLI 的编译进度不是用户操作；页面 INFO 的门限不能放开工具输出。
        if self.source.module == "nuxt" && level < Level::Warning {
            return;
        }
        let mut event = diagnostic::event(self.source.module, trimmed, level);
        event.channel = Some(self.channel.into());
        if self.oversized {
            *event.cause.as_mut().unwrap_or(&mut event.message) = OMITTED.into();
        }
        self.event = Some(event);
    }

    fn emit_devtools_auth(&mut self, text: &str) -> bool {
        // consola 的图形框和纯文本框使用不同边线；只在匹配时忽略边线。
        let body = text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '│' | '|' | '>'));
        if body.is_empty() && !self.oversized {
            return false;
        }
        // 授权码可能跨管道分块和刷新；下一条非空行仍是盒中的私密正文。
        let prompt = body == "Or manually copy and paste the following token:";
        let code = std::mem::replace(&mut self.awaiting_auth_code, prompt);
        let auth_url = (body.starts_with("http://") || body.starts_with("https://")) && body.contains("/__nuxt_devtools__/auth?");
        let heading = body.starts_with("A browser is requesting permissions of ") && body.ends_with(" from the DevTools UI.");
        if !(prompt || code || auth_url || heading) {
            return false;
        }
        self.flush();
        if prompt {
            // 保留操作提示，不转发授权 URL、提示正文或裸授权码。
            let mut event = Event::unlocated(
                Level::Info,
                ("desktop", "devtools_auth_request"),
                "Nuxt DevTools 请求授权。请在项目目录的另一终端运行 pnpm devtools:auth，将授权码粘贴回面板。",
            );
            event.channel = Some(self.channel.into());
            let _delivered = self.source.logger.rust(event);
        }
        true
    }

    pub(super) fn flush(&mut self) {
        if let Some(mut event) = self.event.take() {
            diagnostic::extract_stack(&mut event);
            // 输出失败时 Logger 已执行后备处理。继续读管道，避免编译器因写满而阻塞。
            let _delivered =
                if self.source.module == "electron" { self.source.logger.electron(event) } else { self.source.logger.nuxt(event) };
        }
    }

    pub(super) fn finish(&mut self) {
        // 已回收的进程可能只来得及写半行，排空最后一条后才允许宿主关闭文件。
        self.end_line();
        self.flush();
    }
}

fn append_detail(detail: &mut String, line: &str, oversized: bool) {
    if detail == OMITTED {
        // 已整体省略的诊断也不能再追加后续分段中的文本。
        return;
    }
    if oversized || detail.len() + line.len() + 1 > MAX_BYTES {
        *detail = OMITTED.into();
        return;
    }
    detail.push('\n');
    detail.push_str(line);
}
