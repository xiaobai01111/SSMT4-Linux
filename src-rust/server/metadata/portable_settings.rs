//! 只迁移已提交的公开首页选择。核验备份需要单独交付的恢复码。
pub(super) mod desktop;
use super::{PORTABLE_SETTINGS_INPUT_LIMIT, configuration, fixed::Store, invalid, objects, plan, sql};
use crate::{
    checksum::hex,
    server::config::{Config, Scope, Settings, home_games},
};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::io::{self, Read};
use uuid::{Uuid, Variant};

const FORMAT: &str = "ssmt4-home-selection";
const VERSION: u32 = 1;
const PACKAGE_LIMIT: usize = 16 * 1024;

// 白名单同时约束可信投影和外部备份，避免透传同一配置中的私有设置。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    home_game_ids: String,
    home_game_selected: String,
}

impl Selection {
    fn settings(&self) -> Settings {
        Settings::from([
            ("home_game_ids".into(), self.home_game_ids.clone()),
            ("home_game_selected".into(), self.home_game_selected.clone()),
        ])
    }

    fn checked_settings(&self) -> io::Result<Settings> {
        let fields = self.settings();
        // 要求字段本身已是业务认可的形式，不在验签前静默归一化。
        if home_games::recovery_fields(&fields).as_ref() != Some(&fields) {
            return Err(invalid_package());
        }
        Config::validate(Scope::Global, &fields).map_err(|_| invalid_package())?;
        Ok(fields)
    }

    fn ids(&self) -> impl Iterator<Item = &str> {
        self.home_game_ids.split(' ')
    }
}

// 只接受首页投影的已知版本；其他作用域不能借同名字段进入备份。
pub(super) fn from_projection(projection: &Value) -> io::Result<Selection> {
    if projection.as_object().map(|o| o.len()) != Some(3)
        || projection["formatVersion"] != 1
        || projection["scope"] != configuration::HOME_KEY
    {
        return Err(invalid_package());
    }
    let fields: Selection = serde_json::from_value(projection["fields"].clone()).map_err(|_| invalid_package())?;
    fields.checked_settings()?;
    Ok(fields)
}

// 两种文档共用字段白名单。声明顺序同时属于旧 JSON 包的规范表示。
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Package {
    format: String,
    format_version: u32,
    source_id: String,
    fields: Selection,
    proof: String,
}

impl Package {
    fn signed_bytes(&self) -> io::Result<Vec<u8>> {
        // 继续使用 v1 元组字节绑定协议、来源和设置，兼容旧包及独立恢复码。
        Ok(serde_json::to_vec(&(&self.format, self.format_version, &self.source_id, &self.fields))?)
    }

    fn to_toml(&self) -> io::Result<String> {
        toml::to_string(self).map_err(|_| invalid_package())
    }

    fn decode(text: &str) -> io::Result<Self> {
        if text.len() > PACKAGE_LIMIT {
            return Err(invalid_package());
        }
        // 旧版规范 JSON 首字节固定。只选择一种解析器，不信任扩展名或尝试宽松回退。
        let legacy = text.starts_with('{');
        let package: Self = if legacy {
            serde_json::from_str(text).map_err(|_| invalid_package())?
        } else {
            toml::from_str(text).map_err(|_| invalid_package())?
        };
        // 禁止通过注释、额外空白、替代转义或字段排列夹带未经认证的内容。
        let canonical = if legacy { serde_json::to_string(&package)? } else { package.to_toml()? };
        if canonical != text {
            return Err(invalid_package());
        }
        Ok(package)
    }

    fn checked(text: &str, code: &str) -> io::Result<Self> {
        let package = Self::decode(text)?;
        if package.format != FORMAT || package.format_version != VERSION || source_id(&package.source_id)? != package.source_id {
            return Err(invalid_package());
        }
        package.fields.checked_settings()?;
        // 恢复码与证明分别验证，不能把包内的证明当作授权。
        let key = hmac::Key::new(hmac::HMAC_SHA256, &decode_key(code).ok_or_else(invalid_code)?);
        let proof = decode_key(&package.proof).ok_or_else(invalid_package)?;
        hmac::verify(&key, &package.signed_bytes()?, &proof).map_err(|_| invalid_code())?;
        Ok(package)
    }

    fn view(&self) -> Value {
        json!({"sourceId": self.source_id, "homeGameIds": self.fields.ids().collect::<Vec<_>>(),
            "homeGameSelected": self.fields.home_game_selected})
    }
}

// 只使用恢复库生成的随机身份，不把设备名或目录作为来源标识。
fn source_id(value: &str) -> io::Result<String> {
    let uuid = Uuid::parse_str(value).map_err(|_| invalid_package())?;
    if uuid.get_variant() != Variant::RFC4122 || uuid.get_version_num() != 4 {
        return Err(invalid_package());
    }
    Ok(uuid.simple().to_string())
}

pub(super) fn index_id(db: &Connection) -> io::Result<String> {
    let id: String = db.query_row("SELECT id FROM identity", [], |row| row.get(0)).map_err(sql)?;
    source_id(&id)
}

// 恢复码、签名和预览令牌共享固定长度的小写十六进制表示。
fn decode_key(text: &str) -> Option<[u8; 32]> {
    let mut bytes = [0; 32];
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(bytes)
}

fn invalid_package() -> io::Error {
    io::Error::other(crate::UiIssue::new("METADATA_PORTABLE_INVALID", "不支持或无法核验这份首页设置备份"))
}

fn invalid_code() -> io::Error {
    io::Error::other(crate::UiIssue::new("METADATA_PORTABLE_CODE", "恢复码与首页设置备份不匹配"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    package_text: String,
    recovery_code: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Restore {
    package_text: String,
    recovery_code: String,
    preview_token: String,
}

// 额外读取一字节区分恰好达到上限和被截断的请求。
fn request<T: DeserializeOwned>(input: impl Read) -> io::Result<T> {
    let mut bytes = Vec::new();
    input.take(PORTABLE_SETTINGS_INPUT_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > PORTABLE_SETTINGS_INPUT_LIMIT {
        return Err(invalid_package());
    }
    // 解析错误可能包含外部输入，不将包正文或恢复码带回诊断。
    serde_json::from_slice(&bytes).map_err(|_| invalid_package())
}

pub(super) fn export() -> io::Result<Value> {
    let store = Store::existing_cached()?.ok_or_else(|| invalid("尚未建立可信恢复库"))?;
    // 固定同一次读事务，在相同可信代次读取首页设置和来源标识。
    let tx = store.db.unchecked_transaction().map_err(sql)?;
    objects::check_index(&tx)?;
    let fields = plan::portable::committed(&tx, &store.objects)?;
    let mut package = Package { format: FORMAT.into(), format_version: VERSION, source_id: index_id(&tx)?, fields, proof: String::new() };
    // 每次导出生成独立恢复码，不复用索引身份或本机凭据。
    let mut code = [0; 32];
    SystemRandom::new().fill(&mut code).map_err(|_| io::Error::other("无法生成首页备份恢复码"))?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, &code);
    package.proof = hex(hmac::sign(&key, &package.signed_bytes()?));
    let text = package.to_toml()?;
    if text.len() > PACKAGE_LIMIT {
        return Err(invalid_package());
    }
    Ok(json!({"packageText": text, "recoveryCode": hex(code)}))
}

// 核验备份不依赖本机库；只有显示对照和签发令牌才读取本地状态。
pub(super) fn inspect(input: impl Read, preview: bool) -> io::Result<Value> {
    let Request { package_text, recovery_code } = request(input)?;
    let package = Package::checked(&package_text, &recovery_code)?;
    let mut view = package.view();
    if !preview {
        return Ok(view);
    }
    let candidate = configuration::value(Scope::Global, &package.fields.settings()).ok_or_else(invalid_package)?;
    // 没有可验证的本地预览仍可检查备份，但不会获得可入队的令牌。
    let local = plan::portable::preview(&candidate, &package_text).ok();
    let current = local.as_ref().and_then(|local| local.current.as_ref());
    // 空数组表明已核验没有已提交配置；null 则表明未能核验现场。
    view["currentHomeGameIds"] = match (local.as_ref(), current) {
        (Some(_), Some(fields)) => json!(fields.ids().collect::<Vec<_>>()),
        (Some(_), None) => json!([]),
        (None, _) => Value::Null,
    };
    view["currentHomeGameSelected"] = json!(current.map(|fields| &fields.home_game_selected));
    view["previewToken"] = json!(local.as_ref().and_then(|local| local.token.as_deref()));
    Ok(view)
}

pub(super) fn restore(input: impl Read) -> io::Result<Value> {
    // 入队必须提供本机签发的令牌，只有恢复码不足以授权替换。
    let Restore { package_text, recovery_code, preview_token } = request(input)?;
    let package = Package::checked(&package_text, &recovery_code)?;
    if decode_key(&preview_token).is_none() {
        return Err(plan::stale());
    }
    let candidate = configuration::value(Scope::Global, &package.fields.settings()).ok_or_else(invalid_package)?;
    // 只登记和预览一致的请求；实际写入留给恢复计划执行器。
    plan::portable::queue(&candidate, &package_text, &preview_token)?;
    Ok(json!({"queued": true}))
}
