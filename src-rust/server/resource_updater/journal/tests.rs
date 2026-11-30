//! 验证发布函数会重新核对活动版本，并把索引留到子清单登记之后。

use super::*;
use crate::server::cache_management::{in_test_home, test_settlement_lease};
use crate::server::resource_updater::{
    ledger::Ledger,
    manifest::INDEX,
    recovery::tests::{assert_sample, open_at, write_sample},
    tests::{CHILD_FIXTURE, open_user_fixture},
};
use ResourceVersion::Legacy;

const PROTON: &str = "Proton/sources.toml";
// 使用分发索引中未出现的目录，验证账本能新增未来资源。
const TOOL: &str = "Tool/sources.toml";

// 返回临时根以维持文件的生命期；每个场景从实际初始化过的 Store 开始。
fn fixture() -> io::Result<(tempfile::TempDir, Store)> {
    let root = tempfile::tempdir()?;
    let store = open_at(root.path())?;
    Ok((root, store))
}

fn proton(version: u64) -> io::Result<Vec<u8>> {
    // 沿用首次引导夹具，只改变其清单发布版本。
    let old = super::super::manifest::header_version(CHILD_FIXTURE.as_bytes())?;
    Ok(CHILD_FIXTURE.replacen(&format!("version = {old}"), &format!("version = {version}"), 1).into_bytes())
}

// 用发布入口生成并验证意图；夹具版本过旧时保留具体的失败原因。
fn draft_proton(store: &Store, version: u64) -> io::Result<(Intent, Ledger)> {
    let bytes = proton(version)?;
    Intent::draft(store, PROTON, (&bytes, Legacy(version)))?.ok_or_else(|| io::Error::other(format!("Proton 测试候选 {version} 未升版")))
}

#[test]
fn publication_cache_signal_requires_a_committed_ledger() -> io::Result<()> {
    in_test_home("server::resource_updater::journal::tests::publication_cache_signal_requires_a_committed_ledger", publication_signal)
}

fn publication_signal() -> io::Result<()> {
    let (signals, _host) = test_settlement_lease()?;
    let (signal, mut store) = (signals.join("resource_updater"), open_user_fixture()?);
    // 首次业务引导提交了已验证的账本；先消费它的通知，隔离后续发布场景。
    assert!(signal.is_file());
    std::fs::remove_file(&signal)?;
    publish(&mut store, PROTON, (&proton(4)?, Legacy(4)))?;
    assert!(signal.is_file());
    std::fs::remove_file(&signal)?;
    stage_committed_ledger(&store)?;
    assert!(!signal.exists());
    drop(store);
    // 账本已落盘但发布日志仍在时，正常重开负责结算，后续状态查询不再重复。
    let recovered = Store::for_user()?;
    assert_eq!(recovered.ledger.version(PROTON)?, Some(Legacy(5)));
    assert!(signal.is_file());
    drop(recovered);
    std::fs::remove_file(&signal)?;
    super::super::resource_command(&["status".into()], io::sink())?;
    assert!(!signal.exists());
    Ok(())
}

fn stage_committed_ledger(store: &Store) -> io::Result<()> {
    // 使用同一正式日志，停在账本改名和 Phase::Ledger 同步后、解绑前。
    let (intent, _) = draft_proton(store, 5)?;
    let mut pending = Pending::begin(&store.disk, intent)?;
    // 与正式发布复用同一份候选原文，重启时只以日志和活动文件为证据。
    store.disk.replace(PROTON, pending.intent.new_manifest.as_bytes())?;
    pending.advance(&store.disk, Phase::Manifest)?;
    store.disk.replace(PACKAGE, pending.intent.new_ledger.as_bytes())?;
    pending.advance(&store.disk, Phase::Ledger)
}

#[test]
fn metadata_defers_only_a_verified_partial_publication() -> io::Result<()> {
    use crate::server::{config::DATABASE_FILE, filesystem::open_existing};
    let (temp, store) = fixture()?;
    let root = temp.path();
    let (intent, _) = draft_proton(&store, 4)?;
    let pending = Pending::begin(&store.disk, intent)?;
    store.disk.replace(PROTON, pending.intent.new_manifest.as_bytes())?;
    drop(store);
    let data = std::fs::rename(root.join("state.sqlite3"), root.join(DATABASE_FILE)).and_then(|()| open_existing(root))?;
    let active = open_existing(&root.join("active"))?;
    let inspect = || super::super::manifest_publication(&data, &active, root);
    let ledger_path = root.join("active").join(PACKAGE);
    let ledger = std::fs::read(&ledger_path)?;
    // 只读检查可核对局部后态，但不能写入待发布的账本。
    assert!(inspect()?);
    let checked_ledger = std::fs::read(&ledger_path)?;
    assert_eq!(checked_ledger, ledger);
    write_sample(&root.join("active").join(PROTON), &proton(5)?)?;
    // 同一路径换成无关版本后，不能继续由旧发布意图推迟报告。
    assert!(inspect().is_err());
    Ok(())
}

#[test]
fn publishes_child_and_ignores_stale_candidates() -> io::Result<()> {
    let (_root, mut store) = fixture()?;
    let bytes = proton(4)?;
    publish(&mut store, PROTON, (&bytes, Legacy(4)))?;
    assert_eq!(store.contents(PROTON)?, bytes);
    assert_eq!(store.ledger.version(INDEX)?, Some(Legacy(1)));
    // 已获锁的旧候选不可以替换活动内容，即使另一份同版本候选字节不同。
    publish(&mut store, PROTON, (b"unused", Legacy(2)))?;
    publish(&mut store, PROTON, (b"unused", Legacy(4)))?;
    assert_eq!(store.contents(PROTON)?, bytes);
    ensure_empty(&store.disk)
}

#[test]
fn refuses_a_higher_active_version_with_a_stale_ledger() -> io::Result<()> {
    let (_root, mut store) = fixture()?;
    let higher = proton(5)?;
    store.disk.replace(PROTON, &higher)?;
    let before = store.disk.read_bytes(PACKAGE)?;
    let rejected = publish(&mut store, PROTON, (&proton(2)?, Legacy(2)));
    assert!(matches!(rejected, Err(error) if error.kind() == io::ErrorKind::InvalidData));
    // 未记录的外部改动须保持原样，恢复入口也不能凭版本号猜测来源。
    assert_eq!(store.disk.read_bytes(PROTON)?, Some(higher));
    assert_eq!(store.disk.read_bytes(PACKAGE)?, before);
    ensure_empty(&store.disk)
}

#[test]
fn publishes_the_index_after_registering_its_new_child() -> io::Result<()> {
    let (_root, mut store) = fixture()?;
    let initial = store.ledger.version(INDEX)?.ok_or_else(|| io::Error::other("夹具索引未登记"))?;
    let version = Legacy(2);
    let text = b"version = 2\nfiles = ['Tool/sources.toml']\n";
    let index = text.as_slice();
    // 登记新子项前不能发布引用它的索引；失败不得抬高已登记索引版本。
    assert!(publish(&mut store, INDEX, (index, version)).is_err());
    assert_eq!(store.ledger.version(INDEX)?, Some(initial));
    publish(&mut store, TOOL, (&proton(3)?, Legacy(3)))?;
    assert_eq!(store.ledger.version(INDEX)?, Some(initial));
    publish(&mut store, INDEX, (index, version))?;
    assert_eq!(store.contents(INDEX)?, index);
    // 从新索引移出的清单仍受账本管理。
    assert_eq!(store.ledger.version(PROTON)?, Some(Legacy(1)));
    assert_eq!(store.ledger.version(TOOL)?, Some(Legacy(3)));
    ensure_empty(&store.disk)
}

#[test]
fn rejects_mismatched_payloads_and_untracked_active_files() -> io::Result<()> {
    let (_root, mut store) = fixture()?;
    // 一项内容校验失败后仍可核对同一个 Store，日志也不会产生副作用。
    let original = store.contents(PROTON)?;
    let candidate = proton(4)?;
    assert!(publish(&mut store, PROTON, (&candidate, Legacy(3))).is_err());
    assert_eq!(store.contents(PROTON)?, original);
    store.disk.replace(TOOL, &candidate)?;
    assert!(publish(&mut store, TOOL, (&proton(5)?, Legacy(5))).is_err());
    assert_eq!(store.disk.read_bytes(TOOL)?, Some(candidate));
    ensure_empty(&store.disk)
}

// 经正式写入器提交一个摘要有效但越权改动 Dxvk 的意图，区分语义错误和文件损坏。
fn stage_unrelated_ledger_change(store: &Store) -> io::Result<()> {
    let (mut intent, mut after) = draft_proton(store, 4)?;
    after.set_version("Dxvk/sources.toml", Legacy(2))?;
    intent.new_ledger = String::from_utf8(after.to_bytes()?).map_err(io::Error::other)?;
    Pending::begin(&store.disk, intent).map(drop)
}

#[test]
fn rejects_inconsistent_ledgers_even_when_the_log_digest_matches() -> io::Result<()> {
    let (_root, mut store) = fixture()?;
    stage_unrelated_ledger_change(&store)?;
    let error = super::super::recovery::recover(&store.disk, &mut store.db)
        .err()
        .ok_or_else(|| io::Error::other("不能把日志摘要当作账本的语义证明"))?;
    assert!(error.to_string().contains("发布范围之外"));
    assert_eq!(store.ledger.version(PROTON)?, Some(Legacy(1)));
    // 矛盾记录不应被发布，也不能被当作无害的未改名意图清除。
    assert!(ensure_empty(&store.disk).is_err());
    Ok(())
}

#[test]
fn changing_a_pending_record_cannot_advance_or_clear_it() -> io::Result<()> {
    let (root, mut store) = fixture()?;
    let (intent, _) = draft_proton(&store, 4)?;
    let mut pending = Pending::begin(&store.disk, intent)?;
    assert!(pending.advance(&store.disk, Phase::Ledger).is_err());
    let log = root.path().join("cache/resource/publication.json");
    // 外部篡改后，阶段推进和删除都要重新验证磁盘上的发布身份。
    write_sample(&log, b"changed outside the lock")?;
    assert!(pending.advance(&store.disk, Phase::Manifest).is_err());
    assert!(pending.clear(&store.disk).is_err());
    assert_sample(&log, b"changed outside the lock")?;
    assert_eq!(store.contents(PROTON)?, proton(1)?);
    let bytes = pending.intent.new_manifest.as_bytes();
    assert!(publish(&mut store, PROTON, (bytes, Legacy(4))).is_err());
    // 损坏仅阻塞当前资源缓存，另一个数据布局仍可独立发布。
    let other = tempfile::tempdir()?;
    let mut independent = open_at(other.path())?;
    publish(&mut independent, PROTON, (bytes, Legacy(4)))?;
    assert_eq!(independent.contents(PROTON)?, bytes);
    Ok(())
}

#[test]
fn reads_legacy_journal_intent_without_changing_its_identity() -> io::Result<()> {
    // 直接读取旧程序的数字字段表示，摘要常量由旧版编码生成。
    // 往返也核对 JSON 类型，避免把数字历史值改写成带引号的文本。
    let old_manifest = [0; 32];
    let raw = serde_json::json!({
        "path": PROTON,
        "old_version": 1,
        "old_manifest": old_manifest,
        "new_version": 4,
        "new_manifest": "version=4\nsources=[]\n",
        "old_ledger": "schema_version=1\n[resources]\nresource=1\nProton=1\n",
        "new_ledger": "schema_version=1\n[resources]\nresource=1\nProton=4\n"
    });
    let intent = Intent::deserialize(&raw)?;
    assert_eq!(serde_json::to_value(&intent)?, raw);
    assert_eq!(
        intent.identity(),
        [
            0xb2, 0x81, 0x73, 0x27, 0xb5, 0x39, 0xd6, 0xc7, 0xa0, 0x48, 0x00, 0x12, 0xd3, 0x15, 0x98, 0x90, 0x8b, 0xcc, 0xa2, 0x91, 0x6d,
            0x5b, 0x2f, 0xa1, 0x3f, 0x26, 0xde, 0x06, 0x10, 0xb4, 0xbc, 0x04,
        ]
    );
    Ok(())
}
