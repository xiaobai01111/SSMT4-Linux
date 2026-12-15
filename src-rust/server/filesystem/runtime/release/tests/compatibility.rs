//! 验证老包安装策略和原格式本机记录的读取兼容。

use super::*;

#[test]
fn previous_toml_records_keep_their_digest_and_unchecked_json_cannot_load() -> io::Result<()> {
    #[derive(Serialize)]
    struct PreviousFixture {
        signed: String,
        files: BTreeMap<String, String>,
    }

    let fixture = Fixture::new();
    let (delivery, files) = input("1.1.0", ABI);
    let old = PreviousFixture { signed: format!("# ssmt4-runtime-ed25519-v1 {}\n{delivery}", "a".repeat(128)), files };
    let bytes = toml::to_string(&old).map_err(io::Error::other)?.into_bytes();
    let digest = sha256(&bytes);
    // 原记录可缺省提交，已有指针继续引用原始字节的摘要。
    let record = Candidate::decode_verified(&fixture.host, bytes)?;
    assert_eq!(record.digest, digest);
    assert_eq!(super::session::release_pin(&format!("signed:{digest}")), Some(digest.as_str()));
    // 与 Runtime 活动记录分离的旧 JSON 格式不能通过 TOML 入口。
    let json = serde_json::to_vec(&old)?;
    assert!(Candidate::decode_verified(&fixture.host, json).is_err());
    Ok(())
}

#[test]
fn reads_previous_unsigned_toml_without_bypassing_its_checksums() -> io::Result<()> {
    let fixture = Fixture::new();
    let (delivery, files) = input("1.1.0", ABI);
    let mut old = Candidate { delivery: Some(delivery), commit: Some(COMMIT.into()), files };
    let verify = |record: &Candidate| {
        let bytes = toml::to_string(record).map_err(io::Error::other)?.into_bytes();
        Candidate::decode_verified(&fixture.host, bytes)
    };
    // 旧的无签名快照应可继续读取，原文变化后必须按旧校验表拒绝。
    assert!(verify(&old).is_ok());
    old.files.get_mut("example/game.toml").unwrap().push(' ');
    assert!(verify(&old).is_err());
    Ok(())
}

#[test]
fn stale_preview_cannot_override_a_rollback_but_explicit_reapply_can() -> io::Result<()> {
    let installed = Installed::new()?;
    let host = &installed.fixture.host;
    let candidate = || installed.fixture.verify("1.0.0");
    installed.publish("1.0.0")?;
    let rolled = installed.rollback()?;
    // 回到随包内容，即使显示的版本号未变化，也不能接受旧的手动确认。
    // 记录的最高版本和当前版本相同，只有内容能够识别被撤销的修订。
    let revision = rolled.revision();
    assert!(rolled.held(&candidate()?));
    let publish = |revision, manual| State::publish(&installed.directory, host, (candidate()?, revision, manual));
    assert!(publish(0, true).is_err());
    assert!(publish(revision, false).is_err());
    let before = installed.selection()?;
    assert_eq!(before.revision(), revision);
    let active = publish(revision, true)?;
    assert!(!active.held(&candidate()?));
    assert_eq!(active.revision(), revision + 1);
    Ok(())
}
