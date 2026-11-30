//! 介绍和截图走公开 Mod 元数据接口，与附件请求分开。
//! 只读取结构化截图，不解析作者正文中的链接或嵌入内容。

use super::{Config, Id, endpoint, invalid, json_body, media};
use crate::server::migoto::remote_mods::{Description, description_text};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::io;
use url::Url;

#[derive(Deserialize)]
struct Profile<'a> {
    #[serde(rename = "_idRow")]
    id: u64,
    #[serde(rename = "_aGame")]
    game: Id,
    #[serde(rename = "_sText")]
    body: Option<String>,
    #[serde(rename = "_sDescription")]
    summary: Option<String>,
    // 媒体单独解析，格式错误不影响已验证身份的正文。
    #[serde(rename = "_aPreviewMedia", borrow)]
    media: Option<&'a RawValue>,
}

pub(in super::super) fn description(config: &Config, game: u64, item: u64) -> io::Result<Description> {
    let mut url = endpoint(&config.details_url, "{item}", item)?;
    let website = endpoint(&config.website_url, "{item}", item)?;
    // 选择与目录同形的媒体字段，不请求附件。
    url.query_pairs_mut().append_pair("_csvProperties", "_idRow,_aGame,_sText,_sDescription,_aPreviewMedia");
    decode_description(&json_body(&url)?, (game, item), &website)
}

fn decode_description(body: &[u8], (game, item): (u64, u64), website: &Url) -> io::Result<Description> {
    let profile: Profile<'_> = serde_json::from_slice(body).map_err(|_| invalid("GameBanana 介绍响应格式不符。"))?;
    if profile.game.id != game {
        return Err(invalid("GameBanana 条目不属于此游戏。"));
    }
    if profile.id != item {
        return Err(invalid("GameBanana 条目编号与请求不符。"));
    }
    Ok(Description { description: description_text(profile.body, profile.summary), images: media::gallery(profile.media, website) })
}

#[cfg(test)]
mod tests {
    use super::{Description, decode_description};
    use serde_json::{Value, json};
    use std::io;
    use url::Url;

    const IDS: (u64, u64) = (18366, 460109);

    fn profile_fixture() -> Value {
        json!({"_idRow":IDS.1,"_aGame":{"_idRow":IDS.0}})
    }

    fn profile_details(fixture: &Value, ids: (u64, u64)) -> io::Result<Description> {
        let website = Url::parse("https://gamebanana.com/mods/460109").map_err(io::Error::other)?;
        decode_description(&serde_json::to_vec(fixture)?, ids, &website)
    }

    #[test]
    fn description_prefers_profile_text_and_falls_back_to_summary() -> anyhow::Result<()> {
        // 普通 Mod 详情的正文与短介绍是两个独立字段；原始标记交给界面转为文本。
        let body = "Author<br><img src='https://outside.example/author.jpg'>";
        let mut fixture = profile_fixture();
        fixture["_sText"] = json!(body);
        fixture["_sDescription"] = json!("Short summary");
        let detail = profile_details(&fixture, IDS)?;
        assert_eq!(detail.description, body);
        // 即使图库不存在，也不从作者正文补图。
        assert!(detail.images.is_empty());
        fixture["_sText"] = json!(" \n");
        assert_eq!(profile_details(&fixture, IDS)?.description, "Short summary");
        let mut empty = profile_fixture();
        empty["_sText"] = Value::Null;
        // IPC 契约总是带数组，调用方不需要区分字段缺失和无图。
        assert_eq!(serde_json::to_value(profile_details(&empty, IDS)?)?, json!({"description": "", "images": []}));
        Ok(())
    }

    #[test]
    fn description_rejects_wrong_game_item_and_malformed_fields() {
        let mut fixture = profile_fixture();
        // 没有正文不豁免校验，不能将错误身份当作空介绍。
        assert!(profile_details(&fixture, (8552, IDS.1)).is_err());
        assert!(profile_details(&fixture, (IDS.0, 460108)).is_err());
        // 容错仅用于媒体，不能把正文协议错误解释成空介绍。
        fixture["_sText"] = json!([]);
        assert!(profile_details(&fixture, IDS).is_err());
    }

    #[test]
    fn description_keeps_ordered_unique_screenshots() -> anyhow::Result<()> {
        let base = "https://images.gamebanana.com/img/ss/mods";
        let first = json!({"_sType":"screenshot","_sBaseUrl":base,"_sFile":"first.jpg",
            "_sFile100":"100-90_first.jpg","_sFile530":"530-90_first.jpg"});
        let mut fixture = profile_fixture();
        fixture["_sText"] = json!("<img src='https://outside.example/author.jpg'>");
        // 坏类型、异站地址、路径片段和重复项都不能遮住后续正常截图。
        fixture["_aPreviewMedia"] = json!({"_aImages":[
            first, null, first,
            {"_sType":"screenshot","_sBaseUrl":"https://gamebanana.com.outside.example","_sFile100":"100-90_outside.jpg"},
            {"_sType":"screenshot","_sBaseUrl":base,"_sFile":"../unsafe.jpg"},
            {"_sType":"video","_sBaseUrl":base,"_sFile":"video.jpg"},
            {"_sType":"screenshot","_sBaseUrl":base,"_sFile100":false,"_sFile530":"530-90_second.jpg"},
            {"_sType":"screenshot","_sBaseUrl":base,"_sFile":"third.jpg"},
            {"_sType":"screenshot","_sBaseUrl":base,"_sFile100":"100-90_fourth.jpg","_sFile":"fourth.jpg"},
            {"_sType":"screenshot","_sBaseUrl":base,"_sFile100":"100-90_fifth.jpg","_sFile":"../unsafe.jpg"},
            {"_sType":"screenshot","_sBaseUrl":base,"_sFile220":"220-90_sixth.jpg",
             "_sFile530":"530-90_sixth.jpg","_sFile800":"800-90_sixth.jpg"}
        ]});
        let detail = profile_details(&fixture, IDS)?;
        // 生成的大图优先；其次可放大合规原图，路径越界时保留同条记录的小图。
        assert_eq!(
            serde_json::to_value(detail.images)?,
            json!([
                {"thumbnail":format!("{base}/100-90_first.jpg"),"preview":format!("{base}/530-90_first.jpg")},
                {"thumbnail":format!("{base}/530-90_second.jpg")},
                {"thumbnail":format!("{base}/third.jpg")},
                {"thumbnail":format!("{base}/100-90_fourth.jpg"),"preview":format!("{base}/fourth.jpg")},
                {"thumbnail":format!("{base}/100-90_fifth.jpg")},
                {"thumbnail":format!("{base}/220-90_sixth.jpg"),"preview":format!("{base}/800-90_sixth.jpg")}
            ])
        );
        Ok(())
    }
}
