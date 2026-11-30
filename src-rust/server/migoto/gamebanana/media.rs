//! 列表与详情共用站点的结构化截图协议，媒体字段失败不阻断文字内容。
//! 截图地址不从作者正文提取，原图也不会进入目录投影。

use super::super::CatalogImage;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::borrow::Cow;
use url::Url;

#[derive(Deserialize)]
struct PreviewMedia<'a> {
    // 单张媒体类型错误不能使同一条目后续截图不可用。
    #[serde(rename = "_aImages", borrow)]
    images: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct Screenshot<'a> {
    #[serde(rename = "_sType")]
    kind: &'a str,
    #[serde(rename = "_sBaseUrl", borrow)]
    base: Cow<'a, str>,
    #[serde(rename = "_sFile", borrow)]
    original: Option<&'a RawValue>,
    // 尺寸字段单独解码，坏预览不能丢弃可用的小图。
    #[serde(rename = "_sFile100", borrow)]
    file100: Option<&'a RawValue>,
    #[serde(rename = "_sFile220", borrow)]
    file220: Option<&'a RawValue>,
    #[serde(rename = "_sFile530", borrow)]
    file530: Option<&'a RawValue>,
    #[serde(rename = "_sFile800", borrow)]
    file800: Option<&'a RawValue>,
}

pub(super) fn catalog_image(media: Option<&RawValue>, website: &Url) -> Option<CatalogImage> {
    screenshots(media).find_map(|screenshot| screenshot.image(website, false))
}

pub(super) fn gallery(media: Option<&RawValue>, website: &Url) -> Vec<CatalogImage> {
    CatalogImage::collect_unique(screenshots(media).filter_map(|screenshot| screenshot.image(website, true)))
}

fn screenshots(media: Option<&RawValue>) -> impl Iterator<Item = Screenshot<'_>> {
    // 容器损坏只省略图片；单张损坏不阻断后续截图。
    let media = media.and_then(|raw| {
        let Ok(media) = serde_json::from_str::<PreviewMedia<'_>>(raw.get()) else {
            return None;
        };
        Some(media)
    });
    media.into_iter().flat_map(|media| media.images).filter_map(|entry| {
        let Ok(screenshot) = serde_json::from_str::<Screenshot<'_>>(entry.get()) else {
            return None;
        };
        Some(screenshot)
    })
}

impl<'a> Screenshot<'a> {
    fn image(&self, website: &Url, gallery: bool) -> Option<CatalogImage> {
        if self.kind != "screenshot" {
            return None;
        }
        let (thumbnail, preview) = self.files(gallery)?;
        let base = screenshot_base(&self.base)?;
        let preview = preview.and_then(|file| screenshot_url(base.clone(), file));
        CatalogImage::new(screenshot_url(base, thumbnail)?.as_str(), preview.as_ref().map(Url::as_str), website)
    }

    fn files(&self, gallery: bool) -> Option<(&'a str, Option<&'a str>)> {
        let small = screenshot_file(self.file100, "100-");
        let medium = screenshot_file(self.file220, "220-");
        let thumbnail = small.or(medium);
        // 目录必须先有小图，不能用大图或原图作为列表封面。
        if !gallery && thumbnail.is_none() {
            return None;
        }

        let large = screenshot_file(self.file530, "530-");
        let preview = screenshot_file(self.file800, "800-").or(large);
        // 详情缺少大尺寸时才选经校验的原图，避免把 100px 小图放大展示。
        let original = gallery.then_some(self.original).flatten();
        let full = preview.or_else(|| screenshot_file(original, ""));
        let thumbnail = thumbnail.or(large).or(full)?;
        Some((thumbnail, full.or(medium).filter(|&file| file != thumbnail)))
    }
}

fn screenshot_base(value: &str) -> Option<Url> {
    // 基地址应当是目录，不接受拼接后仍会保留的查询串或片段。
    let Ok(base) = Url::parse(value) else {
        return None;
    };
    let has_query = base.query().is_some();
    if has_query || base.fragment().is_some() {
        return None;
    }
    Some(base)
}

fn screenshot_file<'a>(raw: Option<&'a RawValue>, prefix: &str) -> Option<&'a str> {
    // 站点有时让尺寸字段指回原图；生成图必须符合尺寸前缀，原图单独读取。
    let Ok(file) = serde_json::from_str::<&str>(raw?.get()) else {
        return None;
    };
    let (stem, ext) = file.strip_prefix(prefix)?.rsplit_once('.')?;
    (!stem.is_empty()
        && matches!(ext, "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif")
        && stem.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')))
    .then_some(file)
}

fn screenshot_url(mut base: Url, file: &str) -> Option<Url> {
    // 文件只能是单个路径段，不能替换 CDN 目录或主机。
    let Ok(mut segments) = base.path_segments_mut() else {
        return None;
    };
    segments.pop_if_empty().push(file);
    drop(segments);
    Some(base)
}

#[cfg(test)]
mod tests {
    use super::super::{Config, catalog_page, invalid};
    use serde_json::{Value, json};

    fn sample_page(records: Value) -> anyhow::Result<Value> {
        let config = Config {
            feed_url: "https://gamebanana.com/apiv11/Game/{game}/Subfeed".into(),
            search_url: "https://gamebanana.com/apiv11/Util/Search/Results".into(),
            details_url: "https://gamebanana.com/apiv11/Mod/{item}/ProfilePage".into(),
            website_url: "https://gamebanana.com/mods/{item}".into(),
            file_url: "https://gamebanana.com/dl/{file}".into(),
            download_hosts: vec!["gamebanana.com".into()],
        };
        // 复用生产目录投影，同时覆盖分页、条目过滤和最终 JSON 形状。
        let body = serde_json::to_vec(&json!({
            "_aMetadata": {"_bIsComplete": false}, "_aRecords": records
        }))?;
        Ok(serde_json::to_value(catalog_page(&body, &config)?)?)
    }

    #[test]
    fn reads_images_from_real_feed_and_search_fields() -> anyhow::Result<()> {
        // Feed 条目 571546 的两张图都有小图，必须按接口顺序取第一张。
        let page = sample_page(json!([
            {"_idRow":571546,"_sModelName":"Mod","_sName":"Gyaru / Agejo Xilonen","_bHasFiles":true,
             "_aPreviewMedia":{"_aImages":[
                {"_sType":"screenshot","_sBaseUrl":"https://images.gamebanana.com/img/ss/mods",
                 "_sFile":"67966b5ebd707.jpg","_sFile220":"220-90_67966b5ebd707.jpg",
                 "_sFile530":"530-90_67966b5ebd707.jpg","_sFile100":"100-90_67966b5ebd707.jpg"},
                {"_sType":"screenshot","_sBaseUrl":"https://images.gamebanana.com/img/ss/mods",
                 "_sFile":"67966b649907e.jpg","_sFile100":"100-90_67966b649907e.jpg"}]}},
            // 搜索条目 401078 的 530px 字段实际指向原图。
            {"_idRow":401078,"_sModelName":"Mod","_sName":"Raiden Sling bikini","_bHasFiles":true,
             "_aPreviewMedia":{"_aImages":[
                {"_sType":"screenshot","_sBaseUrl":"https://images.gamebanana.com/img/ss/mods",
                 "_sFile":"631cdbdda144a.jpg","_sFile220":"220-90_631cdbdda144a.jpg",
                 "_sFile530":"631cdbdda144a.jpg","_sFile100":"100-90_631cdbdda144a.jpg"}]}}
        ]))?;
        let items = &page["items"];
        assert_eq!(page["more"], true);
        assert_eq!(items[0]["image"]["thumbnail"], "https://images.gamebanana.com/img/ss/mods/100-90_67966b5ebd707.jpg");
        assert_eq!(items[0]["image"]["preview"], "https://images.gamebanana.com/img/ss/mods/530-90_67966b5ebd707.jpg");
        assert_eq!(items[1]["image"]["thumbnail"], "https://images.gamebanana.com/img/ss/mods/100-90_631cdbdda144a.jpg");
        assert_eq!(items[1]["image"]["preview"], "https://images.gamebanana.com/img/ss/mods/220-90_631cdbdda144a.jpg");
        Ok(())
    }

    #[test]
    fn skips_videos_and_bad_images_without_losing_mods() -> anyhow::Result<()> {
        let base = "https://images.gamebanana.com/img/ss/mods/";
        let page = sample_page(json!([
            // 无媒体、坏容器、只有原图三种情况都仅省略图片。
            {"_idRow":1,"_sModelName":"Mod","_sName":"无媒体","_bHasFiles":true},
            {"_idRow":2,"_sModelName":"Mod","_sName":"坏媒体","_bHasFiles":true,"_aPreviewMedia":false},
            {"_idRow":3,"_sModelName":"Mod","_sName":"只有原图","_bHasFiles":true,"_aPreviewMedia":{"_aImages":[
                {"_sType":"screenshot","_sBaseUrl":base,"_sFile":"original.jpg","_sFile100":"original.jpg",
                 "_sFile220":"220-90_archive.zip","_sFile530":"530-90_original.jpg"}]}},
            {"_idRow":4,"_sModelName":"Mod","_sName":"混合媒体","_bHasFiles":true,"_aPreviewMedia":{"_aImages":[
                // 视频即使提供合法形式的文件名也不能当作截图。
                {"_sType":"video","_sBaseUrl":base,"_sFile100":"100-90_video.jpg"},
                null,
                // 路径或主机不安全时继续找同一条目的下一张截图。
                {"_sType":"screenshot","_sBaseUrl":base,"_sFile100":"100-90_../escaped.jpg"},
                {"_sType":"screenshot","_sBaseUrl":"https://example.org","_sFile100":"100-90_unrelated.jpg"},
                {"_sType":"screenshot","_sBaseUrl":base,"_sFile100":{},"_sFile220":"220-90_valid.jpg",
                 "_sFile530":"/530-90_invalid.jpg"}]}},
            {"_idRow":5,"_sModelName":"Mod","_sName":"无附件","_bHasFiles":false},
            {"_idRow":6,"_sModelName":"Tool","_sName":"非 Mod","_bHasFiles":true}
        ]))?;
        let items = page["items"].as_array().ok_or_else(|| invalid("缺少目录条目"))?;
        assert_eq!(items.len(), 4);
        assert!(items[..3].iter().all(|item| item.as_object().is_some_and(|entry| !entry.contains_key("image"))));
        assert_eq!(items[3]["id"], 4);
        assert_eq!(items[3]["image"]["thumbnail"], "https://images.gamebanana.com/img/ss/mods/220-90_valid.jpg");
        // 放大可复用 thumbnail，不序列化坏掉的大图字段。
        assert!(items[3]["image"].as_object().is_some_and(|image| !image.contains_key("preview")));
        Ok(())
    }
}
