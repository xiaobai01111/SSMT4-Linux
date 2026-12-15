//! Nexus 适配器只把公开目录、网页链接和已校验的归档交给 Mod 安装流程。
//! API 密钥、网站许可和临时 CDN 地址不进入界面或任务记录。

mod api;
mod catalog;
mod config;
mod download;
mod files;
#[cfg(test)]
mod tests;

use super::{
    CatalogImage,
    endpoint::endpoint,
    invalid,
    remote_mods::{Description, description_text},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use std::borrow::Cow;
use std::io;
use ureq::{Body, http::Response};
use url::Url;

pub(super) use catalog::catalog;
pub(super) use config::Config;
pub(super) use config::check_game as validate_game;
pub(super) use download::{DownloadRequest, download};
pub(super) use files::details;

#[derive(Deserialize)]
struct ModDescription {
    #[serde(deserialize_with = "api::decimal")]
    game_scoped_id: u64,
    description: Option<String>,
    summary: Option<String>,
    // 详情使用 adult_content，不能混用搜索响应中的 adult。
    adult_content: Option<Value>,
    gallery_images: Option<Box<RawValue>>,
    primary_image: Option<Box<RawValue>>,
}

pub(super) fn description(config: &Config, (game, item): (&str, u64)) -> io::Result<Description> {
    config::check_game(game)?;
    let id = item.to_string();
    let slots = [("{game}", game), ("{item}", id.as_str())];
    let url = endpoint(&config.details_url, &slots)?;
    let website = endpoint(&config.website_url, &slots)?;
    // 游戏作用域详情可匿名访问，不读取本地密钥或附件索引。
    let request = api::api_request(&url, None)?;
    decode_description(api::exchange(&api::client(12), request, ())?, item, &website)
}

fn decode_description(response: Response<Body>, item: u64, website: &Url) -> io::Result<Description> {
    let metadata: ModDescription = api::decode_data(response)?;
    // 网页编号是游戏内 ID，不能用全局 ID 替代。
    if metadata.game_scoped_id != item {
        return Err(invalid("Nexus Mods 条目编号与请求不符。"));
    }
    Ok(Description { images: metadata.images(website), description: description_text(metadata.description, metadata.summary) })
}

impl ModDescription {
    fn images(&self, website: &Url) -> Vec<CatalogImage> {
        // 仅明确标记为非成人内容时使用清晰尺寸；缺失或坏类型都走模糊图。
        // 原始字段以借用字节延后解析，错误尺寸不阻断正文或其他有效图。
        let clear = matches!(self.adult_content, Some(Value::Bool(false)));
        let gallery = self.gallery_images.as_deref().and_then(|raw| {
            // 仅丢弃无效图库；单独声明的主图仍有机会按同一策略显示。
            let Ok(entries) = serde_json::from_str::<Vec<&RawValue>>(raw.get()) else {
                return None;
            };
            Some(entries)
        });
        let mut images = CatalogImage::collect_unique(gallery.into_iter().flatten().filter_map(|raw| gallery_image(raw, clear, website)));
        // 首图可能也是图库第一项，只有图库不可用时才单独读取它。
        if images.is_empty() {
            images.extend(self.primary_image.as_deref().and_then(|raw| gallery_image(raw, clear, website)));
        }
        images
    }
}

#[derive(Deserialize)]
struct GalleryImage<'a> {
    // 各尺寸单独读取；损坏的预览字段不能遮住合法小图。
    #[serde(borrow)]
    thumbnail_url: Option<&'a RawValue>,
    #[serde(borrow)]
    large_thumbnail_url: Option<&'a RawValue>,
    #[serde(borrow)]
    blurred_thumbnail_url: Option<&'a RawValue>,
    #[serde(borrow)]
    blurred_large_thumbnail_url: Option<&'a RawValue>,
}

fn gallery_image(raw: &RawValue, clear: bool, website: &Url) -> Option<CatalogImage> {
    let Ok(image) = serde_json::from_str::<GalleryImage<'_>>(raw.get()) else {
        return None;
    };
    // 即使匿名详情也包含原图 url，图库只消费当前策略允许的缩略尺寸。
    let (thumbnail, preview) = if clear {
        (image.thumbnail_url, image.large_thumbnail_url)
    } else {
        (image.blurred_thumbnail_url, image.blurred_large_thumbnail_url)
    };
    let preview = gallery_url(preview);
    gallery_url(thumbnail)
        .and_then(|url| CatalogImage::new(&url, preview.as_deref(), website))
        .or_else(|| CatalogImage::new(preview.as_deref()?, None, website))
}

#[derive(Deserialize)]
struct GalleryUrl<'a>(#[serde(borrow)] Cow<'a, str>);

fn gallery_url(raw: Option<&RawValue>) -> Option<Cow<'_, str>> {
    let Ok(GalleryUrl(url)) = serde_json::from_str(raw?.get()) else {
        return None;
    };
    Some(url)
}

// 输出中的编号均为游戏内编号，可用于站点页面和后续选择。
#[derive(Serialize)]
struct Item {
    id: u64,
    name: String,
    author: Option<String>,
    category: Option<String>,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<CatalogImage>,
}

#[derive(Serialize)]
pub(super) struct CatalogPage {
    items: Vec<Item>,
    more: bool,
}

// 附件 URL 是网站交互入口，而不是携带签名的下载链接。
#[derive(Serialize)]
pub(super) struct Attachment {
    pub id: u64,
    name: String,
    size: u64,
    pub url: String,
}

#[derive(Serialize)]
pub(super) struct Details {
    pub name: String,
    pub files: Vec<Attachment>,
}

// 借用用户提供的不透明许可，只在单次 API 请求期间使用。
pub(super) struct Permit<'a> {
    pub key: &'a str,
    pub expires: u64,
}
