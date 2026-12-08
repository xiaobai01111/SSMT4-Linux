//! 将档案绑定和来源的逻辑键分开：目录移动必须重新核对，来源摘要不随目录移动。
//! 来源文本仅接受实际桌面用到的两种形状；传递给进程时仍不包含账户名、路径或参数。
//! 可信头按来源摘要分组，观测则另行确认实际 Chromium 持有的目录代次。
use super::{payload::bad_record, unavailable};
use crate::server::{
    filesystem::{UserDirs, descriptor, ensure_writable_mount, mount_id, open_existing, volume},
    metadata::{fixed::Store, invalid, objects, scan, sql, witness::ObjectDirectory},
};
use std::{
    fs::File,
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use url::Url;

pub(super) const FILE_ORIGIN: &str = "file://";
pub(super) const BOOKMARKS: &str = "browser-bookmarks";
pub(super) const MODS: &str = "browser-mod-preferences";
pub(super) const DRAFT: &str = "browser-draft";
pub(super) const PROFILE_DIR: &str = "electron";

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

pub(in crate::server::metadata) struct Profile {
    pub path: PathBuf,
    pub identity: String,
    // 公开路径只供启动参数使用；交接核验依赖固定的目录描述符。
    directory: File,
    root: Option<File>,
}

impl Profile {
    /// 档案必须是真实的用户目录；卷标识不依赖本次挂载的设备号。
    pub(super) fn locate(data: &Path) -> io::Result<Self> {
        Self::in_root(data, &open_existing(data)?)
    }

    // 调用者已经绑定活动根，不能重新按路径打开并把替代目录当作原件。
    pub(super) fn active(data: &Path, root: &File) -> io::Result<Self> {
        Self::in_root(data, root)
    }

    fn in_root(data: &Path, root: &File) -> io::Result<Self> {
        let path = data.join(PROFILE_DIR);
        let directory = crate::server::task_cache::local_child(root, PROFILE_DIR.as_ref())?;
        let md = directory.metadata()?;
        if md.dev() != root.metadata()?.dev() || md.uid() != rustix::process::getuid().as_raw() || md.mode() & 0o022 != 0 {
            return Err(invalid("Chromium 档案目录不在活动数据卷或不属于用户"));
        }
        Ok(Self { path, identity: profile_identity(&volume::identify(root)?, md.ino()), directory, root: Some(root.try_clone()?) })
    }

    // 私有工作树的逻辑身份可来自原件，实际目录见证始终来自工作树自己的 FD。
    pub(super) fn staged(path: PathBuf, identity: String, directory: File) -> Self {
        Self { path, identity, directory, root: None }
    }

    /// 只读校验不领用新档案。只有可验证的观测才可建立首次绑定。
    pub(super) fn check_binding(&self, store: &Store) -> io::Result<()> {
        self.verify_handoff()?;
        self.binding(store)?.check(&self.identity)
    }

    pub(super) fn require_binding(&self, store: &Store) -> io::Result<()> {
        let binding = self.binding(store)?;
        if binding.expected.as_deref() != Some(self.identity.as_str()) {
            return Err(invalid("会话的 Chromium 档案绑定无法核对"));
        }
        Ok(())
    }

    fn binding(&self, store: &Store) -> io::Result<ProfileBinding> {
        let root = self.root.as_ref().ok_or_else(unavailable)?;
        ProfileBinding::load(root, &store.db, &store.objects)
    }

    pub(super) fn open_handoff(&self) -> io::Result<File> {
        self.verify_handoff()?;
        self.directory.try_clone()
    }

    // 核对只读挂载使用已验证的档案，不根据同名路径推断是否可写。
    pub(super) fn check_write_mount(&self) -> io::Result<()> {
        ensure_writable_mount(&self.directory)
    }

    pub(in crate::server::metadata) fn verify_handoff(&self) -> io::Result<()> {
        if self.root.is_some() {
            let dirs = UserDirs::current()?;
            return self.verify_active(&dirs.data_dir(), &dirs.open_data_dir()?);
        }
        self.verify_directory(&open_existing(&self.path)?)
    }

    fn verify_active(&self, data: &Path, root: &File) -> io::Result<()> {
        if self.path.parent() != Some(data) || !same_attachment(self.root.as_ref().ok_or_else(unavailable)?, root)? {
            return Err(handoff_changed());
        }
        self.verify_directory(&crate::server::task_cache::local_child(root, PROFILE_DIR.as_ref())?)
    }

    fn verify_directory(&self, named: &File) -> io::Result<()> {
        if !self.matches_directory(named)? {
            return Err(handoff_changed());
        }
        Ok(())
    }

    pub(super) fn matches_directory(&self, file: &File) -> io::Result<bool> {
        same_attachment(&self.directory, file)
    }

    pub(super) fn held_path(&self) -> PathBuf {
        descriptor(&self.directory)
    }

    /// 已绑定档案的目录身份不能由一次新观测覆盖。
    pub(super) fn bind(&self, store: &Store) -> io::Result<()> {
        self.verify_handoff()?;
        let binding = self.binding(store)?;
        binding.check(&self.identity)?;
        if !binding.stable {
            scan::save(&store.db, &binding.key, &self.identity)?;
        }
        Ok(())
    }
}

fn handoff_changed() -> io::Error {
    invalid("交接期间 Chromium 档案目录已改变")
}

pub(super) fn same_attachment(left: &File, right: &File) -> io::Result<bool> {
    // 相同设备号和 inode 也可能来自另一个绑定挂载，交接须区别两者。
    let (a, b) = (left.metadata()?, right.metadata()?);
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()) && mount_id(left)? == mount_id(right)?)
}

/// 主窗口需要原档案的正式授权，与业务数据库能否启动无关。
pub(in crate::server::metadata) fn startup_profile(allow_bind: bool) -> io::Result<(Profile, File)> {
    let dirs = UserDirs::current()?;
    let data = dirs.data_dir();
    let root = dirs.open_data_dir()?;
    // 固定库不可用时只可降级到有实际 Chromium 状态的目录，不能写入绑定。
    let profile = match Store::existing() {
        Ok(Some(store)) => tracked_profile((&data, &root), &store, allow_bind),
        Ok(None) => existing_storage(&data, &root),
        Err(error) => existing_storage(&data, &root)
            .map_err(|unverified| io::Error::new(unverified.kind(), format!("{unverified}；绑定库不可用（{}）", error.kind()))),
    }?;
    let directory = profile.open_handoff()?;
    Ok((profile, directory))
}

// 绑定库离线时只重用有实际 Chromium 状态的目录，不接管同名空壳。
fn existing_storage(data: &Path, root: &File) -> io::Result<Profile> {
    let profile = Profile::in_root(data, root)?;
    let held = profile.held_path();
    if ["Local State", "Preferences", "IndexedDB", "Local Storage"].iter().any(|name| held.join(name).exists()) {
        return Ok(profile);
    }
    Err(invalid("Chromium 档案无法核验"))
}

// 已有绑定即使未读取到原件也不能通过启动流程重新领用。
fn tracked_profile((data, root): (&Path, &File), store: &Store, allow_bind: bool) -> io::Result<Profile> {
    let binding = ProfileBinding::load(root, &store.db, &store.objects)?;
    profile_not_pending(&store.db)?;
    let profile = open_startup_profile((data, root), allow_bind && binding.expected.is_none())?;
    binding.check(&profile.identity)?;
    verify_existing_records(store, &profile, binding.expected.is_none())?;
    // 首次登记目录身份后才能开放页面；缺失或异常不会走到这个写点。
    if allow_bind && !binding.stable {
        profile.verify_handoff()?;
        scan::save(&store.db, &binding.key, &profile.identity)?;
    }
    Ok(profile)
}

// 确认写下的待办与在线发现的故障都必须先交回独占维护。
fn profile_not_pending(db: &rusqlite::Connection) -> io::Result<()> {
    use super::{PROFILE_PLAN, RECOVERY_ORIGIN};
    if scan::state::<serde_json::Value>(db, PROFILE_PLAN)?.is_some() || scan::state::<String>(db, RECOVERY_ORIGIN)?.is_some() {
        return Err(invalid("Chromium 档案尚待恢复核验"));
    }
    Ok(())
}

// 已绑定而缺失不能触发 Chromium 默认初始化，即使活动数据根仍可访问。
fn open_startup_profile((data, root): (&Path, &File), allow_create: bool) -> io::Result<Profile> {
    match Profile::in_root(data, root) {
        Err(error) if allow_create && error.kind() == io::ErrorKind::NotFound => {
            crate::server::task_cache::child(root, PROFILE_DIR.as_ref())?;
            Profile::in_root(data, root)
        }
        result => result,
    }
}

fn verify_existing_records(store: &Store, profile: &Profile, unbound: bool) -> io::Result<()> {
    // 空白档案能作为新安装使用，但不能就此领用已有的可信头。
    use super::rebuild::{has_lost_values, probe::STORAGE};
    let held = profile.held_path();
    let has_storage = STORAGE.iter().any(|name| held.join(name).exists());
    if (unbound || !has_storage) && has_lost_values(&store.db, profile, None)? {
        return Err(invalid("原 Chromium 档案内容缺失或无法核验"));
    }
    Ok(())
}

pub(super) struct ProfileBinding {
    pub key: String,
    pub expected: Option<String>,
    stable: bool,
}

impl ProfileBinding {
    pub fn load(root: &File, db: &rusqlite::Connection, objects: &ObjectDirectory) -> io::Result<Self> {
        let stat = root.metadata()?;
        let volume = volume::identify(root)?;
        let key = binding_key(&volume, stat.ino());
        if super::rebuild::compensation_root(db)?.as_deref() == Some(key.as_str()) {
            return Err(super::rebuild::compensation_issue());
        }
        // 卷级键已落盘时不再读取旧设备号，避免过时登记覆盖新绑定。
        let expected = scan::state(db, &key)?;
        if expected.is_some() {
            return Ok(Self { key, expected, stable: true });
        }
        let expected = legacy_binding((root, &stat), (db, objects), &volume)?;
        if expected.is_none() && has_binding(db)? {
            return Err(invalid("无法证明活动数据根是原 Chromium 档案所在的卷"));
        }
        Ok(Self { key, expected, stable: false })
    }

    fn check(&self, identity: &str) -> io::Result<()> {
        if self.expected.as_deref().is_some_and(|expected| expected != identity) {
            return Err(invalid("Chromium 档案的目录身份已改变"));
        }
        Ok(())
    }
}

fn legacy_binding(
    (root, stat): (&File, &std::fs::Metadata),
    (db, objects): (&rusqlite::Connection, &ObjectDirectory),
    volume: &str,
) -> io::Result<Option<String>> {
    // 只有固定恢复库见证的同卷根才能采用旧设备号；外卷的旧数字不能证明磁盘未被替换。
    if stat.dev() != objects.metadata()?.dev() {
        return Ok(None);
    }
    let (registered, _) = objects.identity(root)?;
    let registered = registered as u64;
    // 优先使用固定库的登记设备号；正在运行的旧版本也可能已经存下当前编号。
    let lookup = |dev| scan::state::<String>(db, &format!("browser-profile-{dev}:{}", stat.ino()));
    for dev in [registered, stat.dev()] {
        if let Some(old) = lookup(dev)? {
            return legacy_identity(volume, dev, &old).map(Some);
        }
    }
    Ok(None)
}

pub(super) fn binding_key(volume: &str, inode: u64) -> String {
    // 与数据库旧设备号解耦的键同时覆盖同卷目录更名和系统重启后的重新编号。
    format!("browser-profile-volume:{}", profile_identity(volume, inode))
}

pub(super) fn has_binding(db: &rusqlite::Connection) -> io::Result<bool> {
    // 查任一历史绑定只是拒绝未经证实的根，不用它反推当前位置。
    let found = db.query_row("SELECT EXISTS(SELECT 1 FROM state WHERE name GLOB 'browser-profile-*')", [], |r| r.get(0));
    found.map_err(sql)
}

fn legacy_identity(volume: &str, mounted: u64, old: &str) -> io::Result<String> {
    // 数字协议只有唯一十进制表示，不把不可信的旧字符串混入稳定身份。
    let (dev, inode) = old.split_once(':').ok_or_else(bad_record)?;
    let inode = inode.parse::<u64>().map_err(|_| bad_record())?;
    if dev.parse::<u64>() != Ok(mounted) || old != format!("{mounted}:{inode}") {
        return Err(bad_record());
    }
    Ok(profile_identity(volume, inode))
}

pub(super) fn profile_identity(volume: &str, inode: u64) -> String {
    format!("{volume}:{inode}")
}

/// 进程参数来自已验证的档案与来源，不从归档载荷中派生路径。
#[derive(Clone, Copy)]
pub(super) struct Endpoint<'a> {
    pub origin: &'a Origin<'a>,
    pub profile: &'a Profile,
}

// 观测可以跨页面任务，但会话 ID 防止已结束任务带着旧授权写入。
/// 在线写入额外绑定布局会话。关窗后仍可读到最后的观测，但不能再写。
#[derive(Clone, Copy)]
pub(super) struct Live<'a> {
    pub endpoint: Endpoint<'a>,
    pub id: &'a str,
}

pub(super) fn store() -> io::Result<Store> {
    Store::existing()?.ok_or_else(unavailable)
}

#[cfg(test)]
mod handoff_tests {
    use super::*;
    use std::fs;

    // 重命名保留 inode，才能独立构造「同档案、不同活动根」的现场。
    fn move_fixture(from: &Path, to: &Path) -> io::Result<()> {
        let moved = fs::rename(from, to);
        moved.map_err(|error| io::Error::new(error.kind(), format!("无法移动 Chromium 测试目录 {}：{error}", from.display())))
    }

    #[test]
    fn active_handoff_rejects_profile_and_data_root_substitutions() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path().join("data");
        let path = data.join(PROFILE_DIR);
        fs::create_dir_all(&path)?;
        let profile = Profile::locate(&data)?;
        profile.verify_active(&data, &open_existing(&data)?)?;

        let held = temp.path().join("held");
        move_fixture(&path, &held)?;
        fs::create_dir(&path)?;
        assert!(profile.verify_active(&data, &open_existing(&data)?).is_err());

        // 同一个档案移到取代活动根的目录中，也不继承本轮根授权。
        move_fixture(&data, &temp.path().join("old-data"))?;
        fs::create_dir(&data)?;
        move_fixture(&held, &path)?;
        let named = open_existing(&path)?;
        assert!(profile.matches_directory(&named)?);
        assert!(profile.verify_active(&data, &open_existing(&data)?).is_err());
        Ok(())
    }

    #[test]
    fn staged_handoff_uses_its_own_directory_and_rejects_a_late_replacement() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("copy");
        fs::create_dir(&path)?;
        // 给旧句柄与同名新目录写入不同值，才能核对交接读数来自哪一侧。
        let write_value = |bytes: &[u8]| fs::write(path.join("value"), bytes);
        write_value(b"authorized copy")?;
        let profile = Profile::staged(path.clone(), "original-volume:7".into(), open_existing(&path)?);
        let handed_off = profile.open_handoff()?;

        move_fixture(&path, &temp.path().join("held"))?;
        fs::create_dir(&path)?;
        write_value(b"replacement")?;

        assert!(profile.verify_handoff().is_err());
        assert!(profile.open_handoff().is_err());
        let held = fs::read(descriptor(&handed_off).join("value"))?;
        let replacement = fs::read(path.join("value"))?;
        assert_eq!(held, b"authorized copy");
        assert_eq!(replacement, b"replacement");
        Ok(())
    }
}
