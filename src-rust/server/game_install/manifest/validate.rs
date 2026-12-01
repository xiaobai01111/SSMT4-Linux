//! 安装动作和每个文件的验证凭据在任何联网之前闭合，路径从不取自 URL。

use super::{
    Asset, Hash, Plan, invalid,
    paths::{Tree, validate_folder, validate_path},
};
use std::{io, net::IpAddr};
use url::Url;

pub(crate) fn hex(s: &str, digits: usize) -> bool {
    // 冻结摘要用于逐字节比较，只接受完整长度的小写十六进制表示。
    s.len() == digits && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// 只校验字面主机；不解析 DNS，不接受解析器宽松处理的整数或八进制写法。
fn loopback(authority: &str) -> bool {
    let host = match authority.strip_prefix('[') {
        Some(ipv6) => ipv6.split_once(']').map(|(host, _)| host),
        None => authority.split(':').next(),
    };
    host.and_then(|h| h.parse::<IpAddr>().ok()).is_some_and(|ip| ip.is_loopback())
}

// 身份和来源均须有效；禁止在错误消息中回显带查询参数的地址。
fn bare_url(url: &Url) -> bool {
    url.host().is_some() && url.username().is_empty() && url.password().is_none() && url.fragment().is_none()
}

fn authority(s: &str) -> Option<&str> {
    // 在 URL 规范化前拒绝歧义的反斜杠和被空用户名隐藏的认证分隔符。
    let (_, rest) = s.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    if host.is_empty() || host.contains('@') || s.contains('\\') || s.chars().any(char::is_control) {
        return None;
    }
    Some(host)
}

pub(crate) fn source_url(s: &str) -> io::Result<Url> {
    // URL crate 接受并规范化缩写/整数 IPv4 和反斜线；明文例外只接受字面 IP。
    let error = || invalid("下载地址必须是无凭据的 HTTPS 或字面回环 HTTP");
    let authority = authority(s).ok_or_else(error)?;
    let url = Url::parse(s).map_err(|_| error())?;
    if !bare_url(&url) {
        return Err(error());
    }
    match url.scheme() {
        "https" => (),
        "http" if loopback(authority) => (),
        _ => return Err(error()),
    }
    Ok(url)
}

pub(crate) fn valid_choice(s: &str) -> bool {
    s.len() <= 256 && !s.chars().any(char::is_control)
}

/// 日志恢复沿用原有展示字段限制，发布协议另外约束稳定键的语法。
pub(crate) fn labels(channel: &str, quality: &str, version: &str) -> io::Result<()> {
    if version.trim().is_empty() || ![channel, quality, version].into_iter().all(valid_choice) {
        return Err(invalid("发布项的渠道、画质或版本无效"));
    }
    Ok(())
}

impl Asset {
    fn same_contents(&self, other: &Self) -> bool {
        self.size == other.size && self.hash == other.hash
    }

    fn validate(&self) -> io::Result<()> {
        let valid = match &self.hash {
            Hash::Md5(v) => hex(v, 32),
            Hash::Sha256(v) => hex(v, 64),
        };
        if !valid || self.urls.is_empty() {
            return Err(invalid(format!("缺少有效的来源或摘要：{}", self.path)));
        }
        // 错误只带相对文件名；源地址可能包含短期签名。
        for s in &self.urls {
            source_url(s).map_err(|e| invalid(format!("{}：{e}", self.path)))?;
        }
        Ok(())
    }
}

// 扫描不原地挪动数组，所有重复索引因此仍对应原始成员。
struct Checked {
    sum: u64,
    duplicates: Vec<(usize, usize)>,
}

fn inspect(assets: &[Asset]) -> io::Result<Checked> {
    let mut tree = Tree::default();
    let mut checked = Checked { sum: 0, duplicates: Vec::new() };
    for (i, asset) in assets.iter().enumerate() {
        asset.validate()?;
        let Some(first) = tree.add(&asset.path, i)? else {
            // checked_add 将长度溢出视为损坏清单，不产生截断的空间预估。
            checked.sum = checked.sum.checked_add(asset.size).ok_or_else(|| invalid("游戏资源总大小溢出"))?;
            continue;
        };
        // 相同路径还须通过内容凭据比较，镜像才能追加到首个记录。
        if !asset.same_contents(&assets[first]) {
            return Err(invalid(format!("同一游戏路径的内容凭据不一致：{}", asset.path)));
        }
        checked.duplicates.push((first, i));
    }
    Ok(checked)
}

// 两个可变切片永不重叠，直接交接 URL 所有权，避免再复制一次签名地址。
fn merge_urls(assets: &mut [Asset], pair: (usize, usize)) {
    let (first, duplicate) = pair;
    let (head, tail) = assets.split_at_mut(duplicate);
    let urls = &mut head[first].urls;
    for url in tail[0].urls.drain(..) {
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 96 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
}

impl Plan {
    fn check_identity(&self) -> io::Result<()> {
        // 根名、入口与选项也是冻结授权的一部分，跨进程恢复时一并验证。
        validate_folder(&self.folder)?;
        validate_path(&self.entry)?;
        if let Some(launcher) = &self.prefix_launcher {
            launcher.validate()?;
        }
        if !valid_id(&self.game_id) || !hex(&self.revision, 64) || !hex(&self.target_sha256, 64) || self.assets.is_empty() {
            return Err(invalid("冻结计划缺少有效的游戏、来源修订、目标摘要或成员"));
        }
        labels(&self.channel, &self.quality, &self.version)
    }

    pub(super) fn normalize(&mut self) -> io::Result<()> {
        self.check_identity()?;
        let checked = inspect(&self.assets)?;
        // 用已验证的成员重新求和，不相信接单前附带的总数字段。
        self.total_size = checked.sum;
        // 完全相同的资产才可合并；无重复时不额外移动文件记录。
        if !checked.duplicates.is_empty() {
            // 介质按序号参与重组或拆包，去重会把引用绑定到不同对象。
            if matches!(self.install, super::Install::Blocks { .. } | super::Install::PatcherPak { .. }) {
                return Err(invalid("冻结的分块计划含重复成员"));
            }
            for pair in checked.duplicates {
                merge_urls(&mut self.assets, pair);
            }
            self.assets.retain(|a| !a.urls.is_empty());
        }
        self.check_action()
    }
}
