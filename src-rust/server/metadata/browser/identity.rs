//! 将档案绑定和来源的逻辑键分开：目录移动必须重新核对，来源摘要不随目录移动。
//! 来源文本仅接受实际桌面用到的两种形状；传递给进程时仍不包含账户名、路径或参数。
//! 可信头按来源摘要分组，观测则另行确认实际 Chromium 持有的目录代次。
use super::{payload::bad_record, unavailable};
use crate::server::{
    filesystem::open_existing,
    metadata::{fixed::Store, invalid, objects, scan},
};
use std::{
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use url::Url;

pub(super) const FILE_ORIGIN: &str = "file://";
pub(super) const BOOKMARKS: &str = "browser-bookmarks";
pub(super) const MODS: &str = "browser-mod-preferences";
pub(super) const DRAFT: &str = "browser-draft";

pub(in crate::server::metadata) fn is_kind(kind: &str) -> bool {
    matches!(kind, BOOKMARKS | MODS | DRAFT)
}

/// 仅浏览器自己的白名单项能用删除凭据作为恢复目标。
pub(in crate::server::metadata) fn supports_deletion(kind: &str) -> bool {
    is_kind(kind)
}

pub(super) struct Origin<'a> {
    pub address: &'a str,
    pub digest: String,
}

impl<'a> Origin<'a> {
    /// 摘要用于索引，不用用户内容拼接绝对恢复路径。
    /// 开发页面保留精准的 HTTP origin，包括端口；静态页面不与它合并。
    pub(super) fn new(address: &'a str) -> io::Result<Self> {
        if address != FILE_ORIGIN {
            validate_loopback(address)?;
        }
        Ok(Self { address, digest: objects::digest(address.as_bytes()) })
    }

    pub(super) fn key(&self, role: &str) -> io::Result<(&'static str, String)> {
        let key = match Role::from_name(role)? {
            Role::Bookmarks => (BOOKMARKS, self.digest.clone()),
            Role::ModPreferences => (MODS, self.digest.clone()),
            Role::Preview => (DRAFT, format!("{}:preview", self.digest)),
            Role::Game(id) => (DRAFT, format!("{}:game:{id}", self.digest)),
        };
        Ok(key)
    }

    /// 索引键必须完整往返校验，不能只匹配来源前缀就决定覆盖哪个草稿。
    pub(super) fn indexed_role(&self, kind: &str, key: &str) -> io::Result<String> {
        let role = match kind {
            BOOKMARKS => "bookmarks".into(),
            MODS => "mod-preferences".into(),
            DRAFT => format!("draft:{}", key.get(65..).ok_or_else(bad_record)?),
            _ => return Err(bad_record()),
        };
        let (actual_kind, actual_key) = self.key(&role)?;
        if (actual_kind, actual_key.as_str()) != (kind, key) {
            return Err(bad_record());
        }
        Ok(role)
    }

    /// 仅在启动和复查中结算与本来源有关的保存回执。
    pub(super) fn owns(&self, kind: &str, key: &str) -> bool {
        let tail = key.strip_prefix(self.digest.as_str());
        is_kind(kind) && tail.is_some_and(|tail| tail.is_empty() || tail.starts_with(':'))
    }
}

// 解析成功仍不够：需要精确匹配 URL 库认定的规范 origin。
fn validate_loopback(address: &str) -> io::Result<()> {
    let bad = || invalid("Chromium 来源无效");
    let url = Url::parse(address).map_err(|_| bad())?;
    if url.scheme() != "http" || url.host_str() != Some("127.0.0.1") || url.origin().ascii_serialization() != address {
        return Err(bad());
    }
    Ok(())
}

/// 只有已知角色才可能构造可信头或保存回执；草稿标识是逻辑键，不是路径。
pub(super) enum Role<'a> {
    Bookmarks,
    ModPreferences,
    Preview,
    Game(&'a str),
}

impl<'a> Role<'a> {
    pub(super) fn from_name(role: &'a str) -> io::Result<Self> {
        match role {
            "bookmarks" => Ok(Self::Bookmarks),
            "mod-preferences" => Ok(Self::ModPreferences),
            "draft:preview" => Ok(Self::Preview),
            _ => role.strip_prefix("draft:game:").filter(|id| valid_game(id)).map(Self::Game).ok_or_else(bad_record),
        }
    }
}

fn valid_game(id: &str) -> bool {
    (1..=96).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

pub(super) struct Profile {
    pub path: PathBuf,
    pub identity: String,
}

impl Profile {
    /// 档案必须是真实的用户目录；该数字身份用于检测同名替换。
    pub(super) fn locate(data: &Path) -> io::Result<Self> {
        let path = data.join("electron");
        let directory = open_existing(&path)?;
        let md = directory.metadata()?;
        if md.uid() != rustix::process::getuid().as_raw() || md.mode() & 0o022 != 0 {
            return Err(invalid("Chromium 档案目录不属于用户或可被其他用户修改"));
        }
        Ok(Self { path, identity: format!("{}:{}", md.dev(), md.ino()) })
    }

    /// 只读校验不领用新档案。只有可验证的观测才可建立首次绑定。
    pub(super) fn check_binding(&self, data: &Path, store: &Store) -> io::Result<()> {
        let binding = self.binding(data, store)?;
        binding.check(&self.identity)
    }

    /// 已绑定档案的目录身份不能由一次新观测覆盖。
    pub(super) fn bind(&self, data: &Path, store: &Store) -> io::Result<()> {
        let binding = self.binding(data, store)?;
        binding.check(&self.identity)?;
        if binding.expected.is_none() {
            scan::save(&store.db, &binding.key, &self.identity)?;
        }
        Ok(())
    }

    // 按活动数据根自身的目录身份存绑定；同一路径被换盘也不会混用旧绑定。
    fn binding(&self, data: &Path, store: &Store) -> io::Result<ProfileBinding> {
        let md = open_existing(data)?.metadata()?;
        let key = format!("browser-profile-{}:{}", md.dev(), md.ino());
        let expected = scan::state(&store.db, &key)?;
        Ok(ProfileBinding { key, expected })
    }
}

struct ProfileBinding {
    key: String,
    expected: Option<String>,
}

impl ProfileBinding {
    fn check(&self, identity: &str) -> io::Result<()> {
        if self.expected.as_deref().is_some_and(|expected| expected != identity) {
            return Err(invalid("Chromium 档案的目录身份已改变"));
        }
        Ok(())
    }
}

/// 进程参数来自已验证的档案与来源，不从归档载荷中派生路径。
#[derive(Clone, Copy)]
pub(super) struct Endpoint<'a> {
    pub origin: &'a Origin<'a>,
    pub profile: &'a Profile,
}

/// 在线写入额外绑定布局会话。关窗后仍可读到最后的观测，但不能再写。
#[derive(Clone, Copy)]
pub(super) struct Live<'a> {
    pub endpoint: Endpoint<'a>,
    pub id: &'a str,
}

pub(super) fn store() -> io::Result<Store> {
    Store::existing()?.ok_or_else(unavailable)
}
