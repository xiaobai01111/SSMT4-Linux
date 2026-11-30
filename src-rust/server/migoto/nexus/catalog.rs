//! v3 搜索始终限制到活动资源指定的游戏，网页地址使用游戏内编号。
//! 分页以服务端总数为准，而不是客户端过滤后显示的条目数。

use super::{
    CatalogImage, CatalogPage, Item,
    api::{api_request, client, decimal, decode_json, exchange},
    config::{Config, check_game, endpoint},
    invalid,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;
use url::Url;

// v3 数字分页最多 100 页，界面不能继续发出必定失败的页码。
const LAST_PAGE: u32 = 100;

#[derive(Serialize)]
struct Search<'a> {
    // 空查询是浏览；上游拒绝向强制最小长度的字段发送空字符串。
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<&'a str>,
    filters: SearchFilters<'a>,
    pagination: SearchPage,
}

#[derive(Serialize)]
struct SearchFilters<'a> {
    games: [&'a str; 1],
}

#[derive(Serialize)]
struct SearchPage {
    // 请求显式使用数字页，而不是 v3 的另一种游标分页。
    #[serde(rename = "type")]
    kind: &'static str,
    page: u32,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
struct SearchGame {
    domain_name: String,
}

#[derive(Deserialize)]
struct Summary {
    // 上游同时返回全局 ID，但客户端、网页和 nxm 都使用游戏内 ID。
    #[serde(deserialize_with = "decimal")]
    game_scoped_id: u64,
    game: SearchGame,
    name: String,
    author: Option<Named>,
    category: Option<Named>,
    // 图片字段类型异常或缺失时只丢弃封面，不影响搜索分页。
    adult: Option<Value>,
    thumbnail_url: Option<Value>,
    blurred_thumbnail_url: Option<Value>,
}

impl Summary {
    fn image(&self, website: &Url) -> Option<CatalogImage> {
        // v3 ModSummary 没有大图预览；应用未提供成人图显示偏好，默认只用模糊图。
        let thumbnail = if self.adult.as_ref()?.as_bool()? { self.blurred_thumbnail_url.as_ref() } else { self.thumbnail_url.as_ref() }?;
        CatalogImage::new(thumbnail.as_str()?, None, website)
    }
}

#[derive(Deserialize)]
struct SearchData {
    mods: Vec<Summary>,
}

#[derive(Deserialize)]
// 只接受与本次请求匹配的分页形状；不把游标误当成页码。
#[serde(tag = "type", rename_all = "snake_case")]
enum Pagination {
    Page { page: u32, page_size: u32, total_count: u64 },
}

#[derive(Deserialize)]
struct SearchResult {
    data: SearchData,
    meta: Pagination,
}

impl SearchResult {
    fn catalog(self, website: &str, game: &str) -> io::Result<CatalogPage> {
        let Pagination::Page { page, page_size, total_count } = self.meta;
        // 乘法扩展到 64 位，避免不可信的返回页大小溢出。
        let more = page < LAST_PAGE && u64::from(page) * u64::from(page_size) < total_count;
        let mut items = Vec::with_capacity(self.data.mods.len());
        // 上游的游戏过滤不是信任边界；独立校验每条结果再生成网页地址。
        for row in self.data.mods.into_iter().filter(|row| row.game.domain_name == game) {
            let id = row.game_scoped_id;
            let url = endpoint(website, &[("{game}", game), ("{item}", &id.to_string())])?;
            let image = row.image(&url);
            items.push(Item {
                id,
                name: row.name,
                author: row.author.map(|value| value.name),
                category: row.category.map(|value| value.name),
                url: url.into(),
                image,
            });
        }
        Ok(CatalogPage { items, more })
    }
}

pub(in super::super) fn catalog(config: &Config, (game, query, page): (&str, &str, u32), token: Option<&str>) -> io::Result<CatalogPage> {
    check_game(game)?;
    if !(1..=LAST_PAGE).contains(&page) {
        return Err(invalid("Nexus Mods 搜索页码无效。"));
    }
    let query = search_term(query)?;
    let url = endpoint(&config.search_url, &[])?;
    // 仅序列化查询条件；密钥由传输层放入受保护的 HTTP 头。
    let body =
        serde_json::to_vec(&Search { query, filters: SearchFilters { games: [game] }, pagination: SearchPage { kind: "page", page } })?;
    // 无密钥也可浏览；只在调用方配置密钥时附带凭据。
    let request = api_request(&url, token)?.method("POST").header("content-type", "application/json");
    let response = exchange(&client(12), request, body)?;
    decode_json::<SearchResult>(response)?.catalog(&config.website_url, game)
}

fn search_term(query: &str) -> io::Result<Option<&str>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(None);
    }
    // 最长长度统计字符而非字节，最短长度则只计可搜索的非空白字符。
    if query.chars().count() > 100 || query.chars().filter(|c| !c.is_whitespace()).nth(1).is_none() {
        return Err(invalid("Nexus Mods 搜索需要至少两个非空白字符，最多 100 个字符。"));
    }
    Ok(Some(query))
}

#[cfg(test)]
mod tests {
    use super::super::tests::config;
    use super::*;
    use serde_json::json;

    #[test]
    fn search_uses_scoped_ids_and_provider_pagination() -> io::Result<()> {
        // URL 样例取自匿名 v3 搜索，不通过详情请求重建图片路径。
        let thumbnail = "https://staticdelivery.nexusmods.com/mods/1704/images/thumbnails/266-0-1477512662.png";
        // 混入另一游戏和大于 32 位的全局 ID，确保两者都不会暴露给界面。
        let rows: SearchResult = serde_json::from_value(json!({
            "data": { "mods": [
                { "id": "7318624272650", "game_scoped_id": "266", "game": { "domain_name": "skyrimspecialedition" },
                  "name": "Patch", "author": { "name": "Uploader" }, "category": null,
                  "adult": false, "thumbnail_url": thumbnail },
                { "id": "47", "game_scoped_id": "88", "game": { "domain_name": "skyrim" },
                  "name": "Other Game", "author": null, "category": { "name": "Patches" } }
            ] },
            "meta": { "type": "page", "page": 1, "page_size": 20, "total_count": 21 }
        }))?;
        // 上游有后续页，即使本页经过游戏归属过滤后只剩一个条目。
        let page = rows.catalog(&config().website_url, "skyrimspecialedition")?;
        assert_eq!(
            serde_json::to_value(page)?,
            json!({
                "items": [{
                    "id": 266, "name": "Patch", "author": "Uploader", "category": null,
                    "url": "https://www.nexusmods.com/games/skyrimspecialedition/mods/266",
                    "image": { "thumbnail": thumbnail }
                }],
                "more": true
            })
        );
        Ok(())
    }

    #[test]
    fn search_only_uses_safe_list_thumbnails() -> io::Result<()> {
        let thumbnail = "https://staticdelivery.nexusmods.com/mods/1704/images/thumbnails/198-8-1506556902.jpg";
        let blurred = "https://images.nexusmods.com/mod-images/1704/tb/med/19/198-8-1506556902.jpg";
        let rows: SearchResult = serde_json::from_value(json!({
            "data": { "mods": [
                { "game_scoped_id": "198", "game": { "domain_name": "skyrimspecialedition" },
                  "name": "Blurred", "adult": true, "thumbnail_url": thumbnail, "blurred_thumbnail_url": blurred },
                { "game_scoped_id": "199", "game": { "domain_name": "skyrimspecialedition" },
                  "name": "Malformed blur", "adult": true, "thumbnail_url": thumbnail, "blurred_thumbnail_url": { "url": blurred } },
                { "game_scoped_id": "200", "game": { "domain_name": "skyrimspecialedition" },
                  "name": "Offsite", "adult": false, "thumbnail_url": "https://outside.example/thumbnail.webp" },
                { "game_scoped_id": "201", "game": { "domain_name": "skyrimspecialedition" },
                  "name": "No thumbnail", "adult": false, "thumbnail_url": null, "large_thumbnail_url": thumbnail }
            ] },
            "meta": { "type": "page", "page": 1, "page_size": 20, "total_count": 4 }
        }))?;
        let page = serde_json::to_value(rows.catalog(&config().website_url, "skyrimspecialedition")?)?;
        assert_eq!(page["items"].as_array().map(Vec::len), Some(4));
        assert_eq!(page["items"][0]["image"], json!({ "thumbnail": blurred }));
        // 拒绝的封面不序列化为空值，也不回退到成人原图或其它尺寸。
        for item in 1..=3 {
            assert!(page["items"][item].as_object().is_some_and(|row| !row.contains_key("image")));
        }
        Ok(())
    }

    #[test]
    fn browsing_omits_the_query_field() -> io::Result<()> {
        // 只输入空白也应走浏览请求，而不是附带空的搜索字段。
        let browse = Search {
            query: search_term("  ")?,
            filters: SearchFilters { games: ["skyrim"] },
            pagination: SearchPage { kind: "page", page: 2 },
        };
        assert_eq!(
            serde_json::to_value(browse)?,
            json!({
                "filters": { "games": ["skyrim"] }, "pagination": { "type": "page", "page": 2 }
            })
        );
        Ok(())
    }
}
