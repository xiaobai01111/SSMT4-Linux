//! 游戏资源和本地 Mod 封面共用位图签名规则。只有已核实的被动媒体才能进入页面。

use base64::{display::Base64Display, prelude::BASE64_STANDARD};
use std::io::{self, Write};

fn format(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', 13, 10, 26, 10, ..] => Some("png"),
        [0xff, 0xd8, 0xff, ..] => Some("jpeg"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("webp"),
        _ => None,
    }
}

// 资源包声明的扩展名必须匹配实际文件头；封面则直接按内容判型。
pub(in crate::server) fn matches(ext: &str, bytes: &[u8]) -> bool {
    format(bytes) == Some(if ext == "jpg" { "jpeg" } else { ext })
}

pub(in crate::server) fn reply(bytes: &[u8], out: impl Write) -> io::Result<()> {
    deliver(bytes, out, crate::server::window_operation_id().is_some())
}

fn deliver(bytes: &[u8], mut out: impl Write, window: bool) -> io::Result<()> {
    if !window {
        return out.write_all(bytes);
    }
    let mime = format(bytes).ok_or_else(|| io::Error::other("游戏图像缺少受支持的位图签名"))?;
    // 格式名和 Base64 字母表都不含 JSON 转义字符，流式编码避免再分配整张背景的副本。
    let data = Base64Display::new(bytes, &BASE64_STANDARD);
    write!(out, r#"{{"image":"data:image/{mime};base64,{data}"}}"#)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use serde_json::Value;

    #[test]
    fn raw_and_window_images_share_signatures() -> io::Result<()> {
        // 直接命令返回原图，窗口使用实际类型，扩展名的两种拼写指向相同的 JPEG。
        for (mime, bytes) in [("png", b"\x89PNG\r\n\x1a\n".as_slice()), ("jpeg", b"\xff\xd8\xff"), ("webp", b"RIFF1234WEBP")] {
            assert!(matches(mime, bytes));
            assert_eq!(matches("jpg", bytes), mime == "jpeg");
            let mut out = Vec::new();
            deliver(bytes, &mut out, false)?;
            assert_eq!(out, bytes);
            out.clear();
            deliver(bytes, &mut out, true)?;
            let reply: Value = serde_json::from_slice(&out)?;
            // 独立编码原始字节以检查整个 JSON 帧，不仅匹配类型前缀。
            let payload = BASE64_STANDARD.encode(bytes);
            assert_eq!(reply["image"], format!("data:image/{mime};base64,{payload}"));
        }
        Ok(())
    }

    #[test]
    fn invalid_cover_never_reaches_page() {
        // 不允许以文字、短头或高位字节伪造可见的 RIFF 标记。
        for bytes in [b"<svg/>".as_slice(), b"RIFF1234WEB", b"\xd2IFF1234WEBP", b"\x89PNG"] {
            let mut out = Vec::new();
            assert!(deliver(bytes, &mut out, true).is_err());
            assert!(out.is_empty());
        }
    }
}
