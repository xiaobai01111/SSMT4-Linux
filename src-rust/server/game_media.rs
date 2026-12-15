//! 游戏库媒体协议。首行是有界的响应元数据，之后直接交付用户选择的本地文件字节。

use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub(super) mod bitmap;
#[cfg(test)]
mod tests;

pub const MEDIA_REQUEST_LIMIT: usize = 32 * 1024;
const PREFIX: &str = "ssmt4-game-media://local/?";
// 与游戏库已支持的本地图标、背景和视频格式保持一致。
const TYPES: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("apng", "image/apng"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("bmp", "image/bmp"),
    ("ico", "image/x-icon"),
    ("svg", "image/svg+xml"),
    ("mp4", "video/mp4"),
    ("m4v", "video/mp4"),
    ("webm", "video/webm"),
    ("ogv", "video/ogg"),
    ("ogg", "video/ogg"),
    ("mov", "video/quicktime"),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    method: String,
    url: String,
    range: Option<String>,
}

fn read_request(input: impl Read) -> io::Result<Request> {
    // 独立运行和桌面业务通道共用同一上限，地址不经过命令行或查询日志。
    let mut bytes = Vec::new();
    input.take(MEDIA_REQUEST_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MEDIA_REQUEST_LIMIT {
        return Err(io::Error::other("媒体请求过长"));
    }
    serde_json::from_slice(&bytes).map_err(|_| io::Error::other("媒体请求格式无效"))
}

fn local_path(address: &str) -> Option<PathBuf> {
    // 和前端的 URLSearchParams 使用相同解码规则，保留中文、空格、井号和百分号。
    address.strip_prefix(PREFIX)?;
    let address = url::Url::parse(address).ok()?;
    let (_, path) = address.query_pairs().find(|(key, _)| key == "path")?;
    if !path.starts_with('/') || path.starts_with("//") || path.contains('\0') {
        return None;
    }
    Some(PathBuf::from(path.as_ref()))
}

fn content_type(path: &Path) -> &'static str {
    // 以配置路径上的最终扩展名为准，不为未知类型推测解码器。
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or_default();
    TYPES.iter().find_map(|&(key, mime)| extension.eq_ignore_ascii_case(key).then_some(mime)).unwrap_or("application/octet-stream")
}

fn number(text: &str) -> Option<u64> {
    // 超出整数范围的尾端仍能裁剪到实际文件，超大起点则落在文件外。
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value = text.parse().unwrap_or(u64::MAX);
    Some(value)
}

fn span(range: &str, size: u64) -> Option<Range<u64>> {
    // 空文件的完整请求允许返回零字节，指定区间后必须能命中至少一个字节。
    if range.is_empty() {
        return Some(0..size);
    }
    let (unit, value) = range.split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (first, last) = value.split_once('-')?;
    // Chromium 可能请求后缀、开放末端或固定区间。内部表示一律为半开区间。
    let start = if first.is_empty() { size.saturating_sub(number(last)?) } else { number(first)? };
    let end = if first.is_empty() || last.is_empty() { size } else { size.min(number(last)?.saturating_add(1)) };
    (start < end).then_some(start..end)
}

fn header(out: &mut impl Write, status: u16, (headers, body): (Value, bool)) -> io::Result<()> {
    // 先刷新首行，播放器可在传输大文件前处理状态、类型和长度。
    serde_json::to_writer(&mut *out, &json!({"status":status,"headers":headers,"body":body}))?;
    out.write_all(b"\n")?;
    out.flush()
}

fn open_media(path: &Path) -> io::Result<File> {
    // 非阻塞打开，再检查同一个句柄。命名管道和设备不能被当作普通媒体读取。
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY).open(path);
    // 保留已有诊断识别的缺失文件编号，不把用户路径拼进消息。
    file.map_err(
        |error| {
            if error.kind() == io::ErrorKind::NotFound { io::Error::new(error.kind(), format!("ENOENT: {error}")) } else { error }
        },
    )
}

pub fn ui_game_media(args: &[OsString], input: impl Read, mut out: impl Write) -> io::Result<()> {
    // 已授权的主文档只能用只读媒体请求，不能通过命令行额外指定文件。
    if !args.is_empty() {
        return Err(io::Error::other("ui-game-media 不接收路径参数"));
    }
    let request = read_request(input)?;
    if !matches!(request.method.as_str(), "GET" | "HEAD") {
        return header(&mut out, 405, (json!({}), false));
    }
    let Some(path) = local_path(&request.url) else {
        return header(&mut out, 404, (json!({}), false));
    };
    let file = open_media(&path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return header(&mut out, 404, (json!({}), false));
    }
    let mut headers = json!({
        "accept-ranges":"bytes", "cache-control":"no-store",
        "content-type":content_type(&path), "x-content-type-options":"nosniff",
    });
    // 文件可被用户在应用外替换，响应禁止缓存，也不允许浏览器自行嗅探类型。
    let size = metadata.len();
    let range = request.range.as_deref().unwrap_or_default();
    let Some(bytes) = span(range, size) else {
        headers["content-range"] = format!("bytes */{size}").into();
        return header(&mut out, 416, (headers, false));
    };
    let status = if range.is_empty() {
        200
    } else {
        headers["content-range"] = format!("bytes {}-{}/{size}", bytes.start, bytes.end - 1).into();
        206
    };
    let length = bytes.end - bytes.start;
    headers["content-length"] = length.to_string().into();
    let body = length > 0 && request.method == "GET";
    header(&mut out, status, (headers, body))?;
    // HEAD 的元数据与 GET 一致，空文件不创建正文。
    if body {
        send(file, bytes, &mut out)?;
    }
    Ok(())
}

fn send(mut file: File, bytes: Range<u64>, out: &mut impl Write) -> io::Result<()> {
    file.seek(SeekFrom::Start(bytes.start))?;
    let count = bytes.end - bytes.start;
    // 浏览器跳转或取消后，管道关闭使复制立即停止。截短文件必须报告提前 EOF。
    if io::copy(&mut file.take(count), out)? != count {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "媒体文件已缩短"));
    }
    Ok(())
}
