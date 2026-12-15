//! 免费下载许可只针对同一 Nexus 游戏、Mod 和附件；不会存盘或回传界面。

use super::{invalid, nexus::Permit};
use std::io;
use url::Url;

// 使用解码后的签名值；交给官方 API 时再按查询参数重新编码。
pub(super) struct Grant {
    key: String,
    expires: u64,
}

impl Grant {
    // 有效期由 Nexus 签发，不接受跨游戏或跨附件复用的下载许可。
    pub(super) fn from_link(raw: &str, scheme: &str, (game, item, file): (&str, u64, u64)) -> io::Result<Self> {
        let url = Url::parse(raw).map_err(|_| invalid("Nexus Mods 下载许可链接无效。"))?;
        if !matches_target(&url, scheme, (game, item, file)) {
            return Err(invalid("Nexus Mods 下载许可不属于所选附件。"));
        }
        let grant = Self::parameters(&url)?;
        let now = time::OffsetDateTime::now_utc().unix_timestamp().max(0) as u64;
        if grant.expires <= now {
            return Err(invalid("Nexus Mods 下载许可已过期。"));
        }
        Ok(grant)
    }

    fn parameters(url: &Url) -> io::Result<Self> {
        let mut key = None;
        let mut expires = None;
        // 拒绝重复的签名字段，其他参数（如 user_id）不发送给 API。
        for (name, value) in url.query_pairs() {
            match name.as_ref() {
                "key" => unique(&mut key, value)?,
                "expires" => unique(&mut expires, value)?,
                _ => {}
            }
        }
        // 只有匹配过的签名才取得所有权；过期字段必须是 Unix 秒数。
        let key = key.filter(|key| !key.is_empty()).ok_or_else(missing)?;
        let expires = expires.and_then(|raw| raw.parse().ok()).ok_or_else(missing)?;
        Ok(Self { key: key.into_owned(), expires })
    }

    pub(super) fn permit(&self) -> Permit<'_> {
        Permit { key: &self.key, expires: self.expires }
    }
}

// 重复字段可能让浏览器和 API 选择不同的值，因此不接受覆盖。
fn unique<T>(field: &mut Option<T>, value: T) -> io::Result<()> {
    field.replace(value).map_or(Ok(()), |_| Err(missing()))
}
fn missing() -> io::Error {
    invalid("Nexus Mods 下载许可缺少有效的签名或期限。")
}

// 非 HTTP 许可不作为网络地址使用，路径只和已选附件编号比较。
fn matches_target(url: &Url, scheme: &str, (game, item, file): (&str, u64, u64)) -> bool {
    let path = format!("/mods/{item}/files/{file}");
    url.scheme() == scheme
        && url.host_str().is_some_and(|host| host.eq_ignore_ascii_case(game))
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.fragment().is_none()
        && url.path() == path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_signed_link_to_the_selected_nexus_file() -> io::Result<()> {
        let url = "nxm://genshinimpact/mods/3/files/42?key=signed%2Bvalue&expires=4102444800";
        let grant = Grant::from_link(url, "nxm", ("genshinimpact", 3, 42))?;
        assert_eq!(grant.permit().key, "signed+value");
        let expired = url.replace("4102444800", "1");
        for (raw, target) in [(url, ("genshinimpact", 3, 43)), (url, ("wutheringwaves", 3, 42)), (&expired, ("genshinimpact", 3, 42))] {
            let rejected = Grant::from_link(raw, "nxm", target).is_err();
            assert!(rejected);
        }
        Ok(())
    }
}
