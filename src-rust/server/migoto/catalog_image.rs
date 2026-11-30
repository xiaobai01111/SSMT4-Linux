//! 目录和详情图片来自站点响应，不是可配置的下载或附件地址。

use crate::server::source_catalog::https;
use serde::Serialize;
use std::collections::HashSet;
use url::Url;

#[derive(Serialize)]
pub(super) struct CatalogImage {
    thumbnail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<String>,
}

impl CatalogImage {
    pub(super) fn new(thumbnail: &str, preview: Option<&str>, website: &Url) -> Option<Self> {
        // 以资源清单中的网页域为边界，既支持同站图片 CDN，也不把附件地址当成封面。
        let host = website.domain()?;
        let site = host.strip_prefix("www.").unwrap_or(host);
        let thumbnail = image_url(thumbnail, site)?;
        let preview = preview.filter(|value| *value != thumbnail).and_then(|value| image_url(value, site));
        Some(Self { thumbnail, preview })
    }

    pub(super) fn collect_unique(images: impl Iterator<Item = Self>) -> Vec<Self> {
        let mut images: Vec<_> = images.collect();
        let mut seen = HashSet::new();
        // 按校验后的小图地址去重，保留站点顺序和首次出现的预览，不复制 URL。
        let duplicates: Vec<_> =
            images.iter().enumerate().filter_map(|(index, image)| (!seen.insert(&image.thumbnail)).then_some(index)).collect();
        // 重复位置已按递增顺序记录；原地移除即可保留图片顺序。
        if !duplicates.is_empty() {
            let mut duplicates = duplicates.into_iter().peekable();
            let mut index = 0;
            images.retain(|_| {
                let unique = duplicates.next_if_eq(&index).is_none();
                index += 1;
                unique
            });
        }
        images
    }
}

fn image_url(value: &str, site: &str) -> Option<String> {
    let url = https(value).ok()?;
    let host = url.domain()?;
    let prefix = host.strip_suffix(site)?;
    // 匹配 DNS 标签边界；同名后缀、非标准端口及含凭据的地址不能触发浏览器请求。
    if !site.contains('.') || !(prefix.is_empty() || prefix.ends_with('.')) || url.port().is_some() {
        return None;
    }
    Some(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_host_must_belong_to_the_configured_website() -> Result<(), url::ParseError> {
        let site = Url::parse("https://www.mods.example/game/42")?;
        let thumbnail = "https://images.mods.example/42-small.webp";
        for value in ["file:///etc/hosts", "https://othermods.example/42", "https://user@mods.example/42", "https://mods.example:8443/42"] {
            assert!(CatalogImage::new(value, None, &site).is_none());
        }
        // 大图被拒不影响合法小图；没有合规小图则整项回退图标。
        let image = CatalogImage::new(thumbnail, Some("https://outside.example/42"), &site);
        assert!(image.is_some_and(|image| image.thumbnail == thumbnail && image.preview.is_none()));
        Ok(())
    }
}
