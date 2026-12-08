//! 只向官方 API 提交网站签名，CDN 连接不携带任何 API 凭据。
//! 临时归档在确认格式与声明长度后才交给受限解包器。

use super::{
    Permit,
    api::{api_request, client, decode_data, exchange, transport},
    config::Config,
    endpoint,
    files::FileCatalogue,
    invalid,
};
use crate::server::{
    download::bounded_http_io,
    filesystem::{UserDirs, descriptor},
    game_install::{archive, manifest::ArchiveFormat},
    migoto::remote_mods::{AttachmentIo, Progress, attachment_io},
};
use serde::Deserialize;
use std::io::{self, Read, Write};
use ureq::{
    Agent, Body,
    http::{Response, StatusCode, header::LOCATION},
};
use url::Url;

#[derive(Deserialize)]
struct SignedLink {
    url: String,
}

#[derive(Deserialize)]
struct SignedLinks {
    links: Vec<SignedLink>,
}

// 把已核验的站点配置、附件身份与本次请求凭据一起借入，不落盘。
pub(in super::super) struct DownloadRequest<'a> {
    pub config: &'a Config,
    pub target: (&'a str, u64, u64),
    pub token: &'a str,
    pub permit: Option<Permit<'a>>,
}

pub(in super::super) fn download(
    request: DownloadRequest<'_>,
    progress: &mut Progress<'_>,
) -> io::Result<(String, (archive::Volume, ArchiveFormat))> {
    // 许可只服务于本次签名获取，不能用作附件归属的替代证据。
    let DownloadRequest { config, target, token, permit } = request;
    let data = UserDirs::current()?.open_data_dir()?;
    let api = client(12);
    // 即使网站许可匹配，也要重新确认版本归属和可安装状态。
    let catalogue = FileCatalogue { config, auth: (&api, token) };
    let (name, attachment) = catalogue.attachment(target, || progress(0, None))?;
    let size = attachment.size_in_bytes;
    progress(0, Some(size))?;
    let url = signed_url(config, (target.0, target.2, permit), (&api, token))?;
    // CDN 请求只携带签名链接，不转发 API token。
    let mut response = cdn_response(config, url, || progress(0, Some(size)))?;
    progress(0, Some(size))?;
    // 匿名暂存文件关闭即删除，失败或取消不会留下半截归档。
    let mut file = tempfile::tempfile_in(descriptor(&data))?;
    let stream = AttachmentIo { body: &mut response.body_mut().as_reader(), file: &mut file };
    let format = read_archive(stream, size, progress)?;
    Ok((name, (archive::Volume { file, length: size, name: attachment.name }, format)))
}

fn link_request(config: &Config, (game, file): (&str, u64), permit: Option<&Permit<'_>>) -> io::Result<Url> {
    let mut url = endpoint(&config.download_url, &[("{game}", game), ("{file}", &file.to_string())])?;
    // 网站签名是不透明数据，只能按查询值编码，不允许追加额外参数。
    if let Some(permit) = permit {
        url.query_pairs_mut().append_pair("key", permit.key).append_pair("expires", &permit.expires.to_string());
    }
    Ok(url)
}

fn signed_url(config: &Config, (game, file, permit): (&str, u64, Option<Permit<'_>>), (api, token): (&Agent, &str)) -> io::Result<Url> {
    let target = link_request(config, (game, file), permit.as_ref())?;
    let reply = exchange(api, api_request(&target, Some(token))?, ())?;
    check_permit_status(reply.status(), permit.is_some())?;
    // 保留所选 CDN 地址自己的签名查询，不改写也不附加 API 凭据。
    decode_data::<SignedLinks>(reply)?
        .links
        .into_iter()
        .find_map(|link| {
            let url = Url::parse(&link.url).ok()?;
            config.allows_download(&url).then_some(url)
        })
        .ok_or_else(|| invalid("Nexus Mods 未返回受信 CDN 的下载地址。"))
}

fn check_permit_status(status: StatusCode, permitted: bool) -> io::Result<()> {
    // 直接下载被拒时，引导用户到网站获取许可；不会自动重发或升级权限。
    if status == StatusCode::FORBIDDEN && !permitted {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Nexus Mods 拒绝直接下载；如需网站授权，请在原站选择 Mod 管理器下载。",
        ));
    }
    if status == StatusCode::BAD_REQUEST && permitted {
        return Err(invalid("Nexus Mods 网站下载授权无效。"));
    }
    if status == StatusCode::GONE {
        return Err(invalid("Nexus Mods 网站下载授权已过期，请在原站重新获取。"));
    }
    Ok(())
}

fn cdn_response(config: &Config, mut url: Url, mut checkpoint: impl FnMut() -> io::Result<()>) -> io::Result<Response<Body>> {
    // 免费下载可能限速，使用独立连接池和较长总时限，不发送 Referer。
    let client = client(20 * 60);
    for _ in 0..4 {
        checkpoint()?;
        let response = bounded_http_io(|| client.get(url.as_str()).call()).map_err(transport)?;
        if response.status() == StatusCode::OK {
            return Ok(response);
        }
        url = redirect_target(config, &url, &response)?;
    }
    Err(invalid("Nexus Mods CDN 重定向次数过多。"))
}

fn redirect_target(config: &Config, url: &Url, response: &Response<Body>) -> io::Result<Url> {
    let status = response.status();
    // 单线程逐跳核对来源；206、304 等响应不能当成完整归档读取。
    if !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
        return Err(invalid(format!("Nexus Mods CDN 未返回完整附件（HTTP {status}）。")));
    }
    let location = response.headers().get(LOCATION).and_then(|value| value.to_str().ok());
    let next = location.and_then(|location| url.join(location).ok()).filter(|next| config.allows_download(next));
    // 不暴露上游提供的 Location；其中可能包含临时签名。
    next.ok_or_else(|| invalid("Nexus Mods CDN 重定向目标不受信任。"))
}

// 探测归档头后仍以完整声明长度为界，进度与落盘字节数必须相同。
fn read_archive(stream: AttachmentIo<'_, impl Read>, size: u64, progress: &mut Progress<'_>) -> io::Result<ArchiveFormat> {
    let mut header = [0; 8];
    let offset = header.len() as u64;
    if size < offset {
        return Err(invalid("Nexus Mods 附件不包含完整的归档头。"));
    }
    bounded_http_io(|| stream.body.read_exact(&mut header)).map_err(attachment_io)?;
    let format = archive_format(&header)?;
    // 解包器需要包括探测字节的原始头，因此这段也必须写入暂存。
    stream.file.write_all(&header).map_err(attachment_io)?;
    progress(offset, Some(size))?;
    stream.copy((offset, size), |copied, _| progress(copied, Some(size)))?;
    Ok(format)
}

fn archive_format(header: &[u8; 8]) -> io::Result<ArchiveFormat> {
    // v3 的名称只是显示标题。仅用文件签名选择解码器，不用它替代解包校验。
    if header.starts_with(b"PK\x03\x04") || header.starts_with(b"PK\x05\x06") {
        return Ok(ArchiveFormat::Zip);
    }
    if header.starts_with(b"7z\xbc\xaf\x27\x1c") {
        return Ok(ArchiveFormat::SevenZip);
    }
    if header == b"Rar!\x1a\x07\x01\x00" {
        return Ok(ArchiveFormat::Rar5);
    }
    Err(invalid("Nexus Mods 附件不是支持的 ZIP、7z 或 RAR5。"))
}

#[cfg(test)]
mod tests {
    use super::super::tests::config;
    use super::*;

    #[test]
    fn website_permit_is_escaped() -> io::Result<()> {
        let config = config();
        let direct = link_request(&config, ("skyrim", 83), None)?;
        assert_eq!(direct.as_str(), "https://api.nexusmods.com/v3/games/skyrim/mod-file-versions/83/download-link");
        // 故意把另一个参数写进签名，验证服务器看到的是完整单值而不是参数注入。
        let permit = Permit { key: "a&expires=1 /+?#", expires: 123 };
        let granted = link_request(&config, ("skyrim", 83), Some(&permit))?;
        let query: Vec<_> = granted.query_pairs().collect();
        assert_eq!(
            query,
            [("key", permit.key), ("expires", "123")]
                .map(|(key, value)| { (std::borrow::Cow::Borrowed(key), std::borrow::Cow::Borrowed(value)) })
        );
        Ok(())
    }

    #[test]
    fn archive_format_uses_magic_not_the_display_name() -> io::Result<()> {
        // 保持正常 ZIP、空 ZIP、7z 和 RAR5 的签名识别；旧 RAR 不交给解包器。
        assert!(matches!(archive_format(b"PK\x03\x04\0\0\0\0")?, ArchiveFormat::Zip));
        assert!(matches!(archive_format(b"PK\x05\x06\0\0\0\0")?, ArchiveFormat::Zip));
        assert!(matches!(archive_format(b"7z\xbc\xaf\x27\x1c\0\0")?, ArchiveFormat::SevenZip));
        assert!(matches!(archive_format(b"Rar!\x1a\x07\x01\x00")?, ArchiveFormat::Rar5));
        assert!(archive_format(b"Rar!\x1a\x07\x00\x00").is_err());
        Ok(())
    }

    // 使用同一复制入口模拟服务端多发，超出的正文不能推进进度。
    #[test]
    fn archive_progress_includes_header_and_rejects_extra_body() -> io::Result<()> {
        let mut body = &b"PK\x03\x04\0\0\0\0rest"[..];
        let mut file = tempfile::tempfile()?;
        let mut updates = Vec::new();
        read_archive(AttachmentIo { body: &mut body, file: &mut file }, 12, &mut |done, size| {
            updates.push((done, size));
            Ok(())
        })?;
        assert_eq!(updates, [(8, Some(12)), (12, Some(12))]);
        assert_eq!(file.metadata()?.len(), 12);
        // 溢出探测不得把额外字节记入进度或写入归档。
        let mut excess = &b"PK\x03\x04\0\0\0\0extra"[..];
        assert!(
            read_archive(AttachmentIo { body: &mut excess, file: &mut file }, 8, &mut |done, _| {
                assert_eq!(done, 8);
                Ok(())
            })
            .is_err()
        );
        assert_eq!(file.metadata()?.len(), 20);
        Ok(())
    }
}
