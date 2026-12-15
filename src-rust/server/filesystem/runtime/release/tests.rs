//! 用本地交付夹具验证文件集合、哈希、来源提交与恢复边界。

use super::*;
use crate::server::filesystem::open_existing;
use serde_json::json;

mod compatibility;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

struct Fixture {
    host: Distribution,
}

impl Fixture {
    // 夹具只覆盖测试模块，验收不依赖当前用户的资源登记。
    fn new() -> Self {
        let host = Distribution { version: ResourceVersion::SemVer([1, 0, 0]), required: BTreeSet::from(["template".into()]) };
        Self { host }
    }

    fn verify(&self, version: &str) -> io::Result<Verified> {
        let (_, files) = input(version, ABI);
        self.candidate_from(files)
    }

    // 仅从入口获取成员路径，测试源也受每次读取的预算限制。
    fn candidate_from(&self, files: Files) -> io::Result<Verified> {
        Candidate::fetch_pinned(&self.host, (COMMIT, files[INDEX].as_bytes().to_vec()), |path, limit| member(&files, path, limit))
    }
}

// 旧记录使用内嵌校验表，当前更新仅读取第二项中的文件。
fn input(version: &str, abi: u32) -> (String, BTreeMap<String, String>) {
    let files = BTreeMap::from([
        (INDEX.into(), format!("version = '{version}'\n[modules]\ntemplate = 'example/game.toml'")),
        ("example/game.toml".into(), format!("version = '{version}'\nactive = true")),
    ]);
    let mut body = format!("version = '{version}'\nabi = {abi}\n");
    for (path, text) in &files {
        body.extend(format!("\n[files.\"{path}\"]\nsize = {}\nsha256 = '{}'\n", text.len(), sha256(text.as_bytes())).chars());
    }
    (body, files)
}

// 请求只能访问同一索引已登记的成员，且长度不超限。
fn member(files: &BTreeMap<String, String>, path: &str, limit: usize) -> io::Result<Vec<u8>> {
    let file = files.get(path).ok_or_else(|| invalid("测试成员缺失"))?;
    assert!(file.len() <= limit);
    Ok(file.as_bytes().to_vec())
}

#[test]
fn validates_index_before_fetching_and_rejects_invalid_toml() -> io::Result<()> {
    let fixture = Fixture::new();
    let (_, original) = input("1.1.0", ABI);
    // 合法旧版可用于比较，低于随包版本的候选不会读取成员。
    let older = input("0.9.9", ABI).1[INDEX].clone();
    assert_eq!(Candidate::peek_version(older.as_bytes())?, ResourceVersion::SemVer([0, 9, 9]));
    let other_abi = format!("abi = 2\n{}", original[INDEX]);
    for rejected in [older, other_abi] {
        let result = Candidate::fetch_pinned(&fixture.host, (COMMIT, rejected.into_bytes()), |_, _| panic!("不合格交付不读取文件"));
        assert!(result.is_err());
    }
    // 语法错误的成员不能加载。
    let mut damaged = original;
    let text = damaged["example/game.toml"].replace("true", "null");
    damaged.insert("example/game.toml".into(), text);
    let changed = fixture.candidate_from(damaged);
    assert!(changed.is_err());
    let candidate = fixture.verify("1.1.0")?;
    candidate.validate(|| {
        assert!(super::session::checking_candidate());
        let value: serde_json::Value = super::super::runtime("template")?;
        assert_eq!(value, json!({"version":"1.1.0","active":true}));
        Ok(())
    })?;
    // 失败的语义校验同样撤销临时快照绑定。
    let invalid_policy = candidate.validate(|| Err(invalid("业务校验失败")));
    assert!(invalid_policy.is_err());
    assert!(!super::session::checking_candidate());
    Ok(())
}

struct Installed {
    fixture: Fixture,
    temporary: tempfile::TempDir,
    directory: File,
}

impl Installed {
    // 落盘操作都限定在测试的私有目录，真实安装位置和用户数据不参与。
    fn new() -> io::Result<Self> {
        let temporary = tempfile::tempdir()?;
        let directory = open_existing(temporary.path())?;
        Ok(Self { fixture: Fixture::new(), temporary, directory })
    }

    fn publish(&self, version: &str) -> io::Result<String> {
        let release = self.fixture.verify(version)?;
        let identity = release.digest.clone();
        let revision = State::load(&self.directory)?.as_ref().map_or(0, State::revision);
        State::publish(&self.directory, &self.fixture.host, (release, revision, false))?;
        Ok(identity)
    }

    // 从磁盘重新读取选择，核对提交失败和回滚都能被后续进程观察。
    fn selection(&self) -> io::Result<State> {
        State::load(&self.directory)?.ok_or_else(|| invalid("缺少已提交的选择记录"))
    }

    // 使用正式回滚入口复查真实的版本、成员摘要和活动选择。
    fn rollback(&self) -> io::Result<State> {
        let rolled_back = State::rollback(&self.directory, &self.fixture.host);
        rolled_back.map_err(|error| io::Error::new(error.kind(), format!("夹具回滚失败：{error}")))
    }
}

#[test]
fn rollback_changes_selection_but_preserves_original_and_version_floor() -> io::Result<()> {
    let installed = Installed::new()?;
    let digest = installed.publish("1.1.0")?;
    let active = installed.publish("1.2.0")?;
    // 损坏当前正文后仍可从原选择记录定位上一份完整交付。
    let damaged = installed.temporary.path().join(format!("{active}.toml"));
    std::fs::write(damaged, "corrupted")?;
    let unverified = Candidate::read(&installed.directory, &active, &installed.fixture.host);
    assert!(unverified.is_err());
    assert_eq!(installed.selection()?.active_digest(), Some(active.as_str()));
    let state = installed.rollback()?;
    assert_eq!(state.current(), ResourceVersion::SemVer([1, 1, 0]));
    assert_eq!(state.active.as_deref(), Some(digest.as_str()));
    // 即使选择了较早版本，更高版本的发布履历仍阻止重复同步。
    assert!(installed.publish("1.2.0").is_err());
    assert_eq!(installed.selection()?.current(), state.current());
    let previous = Candidate::read(&installed.directory, &digest, &installed.fixture.host)?;
    assert_eq!(previous.snapshot.value::<serde_json::Value>("template")?["version"], "1.1.0");
    Ok(())
}

#[test]
fn unreadable_destination_cannot_move_current_selection() -> io::Result<()> {
    let installed = Installed::new()?;
    let expected = installed.publish("1.1.0")?;
    // 同名目录模拟候选文件发布失败，之前的活动选择必须保持可读。
    let blocked = installed.fixture.verify("1.2.0")?;
    std::fs::create_dir(installed.temporary.path().join(format!("{}.toml", blocked.digest)))?;
    let attempt = State::publish(&installed.directory, &installed.fixture.host, (blocked, 1, false));
    assert!(attempt.is_err());
    assert_eq!(installed.selection()?.active.as_deref(), Some(expected.as_str()));
    let bundled = installed.rollback()?;
    assert_eq!(bundled.current(), installed.fixture.host.version());
    assert!(bundled.active.is_none());
    Ok(())
}

#[test]
fn rollback_after_application_update_uses_the_newer_bundle() -> io::Result<()> {
    let mut installed = Installed::new()?;
    installed.publish("1.1.0")?;
    installed.publish("1.2.0")?;
    // 程序升级使历史回滚点过期，新随包版本接管选择。
    installed.fixture.host.version = ResourceVersion::SemVer([1, 1, 5]);
    let selected = installed.rollback()?;
    assert_eq!(selected.current(), installed.fixture.host.version());
    assert!(selected.active.is_none());
    assert!(installed.publish("1.1.6").is_err());
    Ok(())
}

// 交付正文相同时，预览和发布仍能按来源提交区分候选。
#[test]
fn record_identity_pins_commit_while_content_is_independent() -> io::Result<()> {
    let fixture = Fixture::new();
    let (_, files) = input("1.1.0", ABI);
    let delivery = files[INDEX].clone();
    assert_eq!(Candidate::peek_version(delivery.as_bytes())?, ResourceVersion::SemVer([1, 1, 0]));
    let candidate = |commit: &str| {
        Candidate::fetch_pinned(&fixture.host, (commit, delivery.as_bytes().to_vec()), |path, limit| member(&files, path, limit))
    };
    let release = candidate(COMMIT)?;
    let next_commit = candidate(&"b".repeat(40))?;
    assert_ne!(release.digest, next_commit.digest);
    assert_eq!(release.content, next_commit.content);
    let record = Candidate::decode_verified(&fixture.host, release.record().to_vec())?;
    assert_eq!(record.digest, release.digest);
    // 无版本号的随包索引沿用自身声明，并保留旧缓存供兼容版本恢复。
    let mut unconfigured = Fixture::new().host;
    unconfigured.version = ResourceVersion::Legacy(0);
    assert!(Candidate::decode_verified(&unconfigured, release.record().to_vec()).is_err());
    let incoming = Candidate::fetch_pinned(&unconfigured, (COMMIT, delivery.into_bytes()), |_, _| panic!("无索引版本不请求文件"));
    assert!(incoming.is_err());
    Ok(())
}
