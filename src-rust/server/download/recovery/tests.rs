//! 在独占目录中验证文件日志与正文，不凭预分配长度推断数据有效。

use super::super::ChunkManifest;
use super::*;
use std::{fs, os::unix::fs::DirBuilderExt, path::Path};

// 任务日志使用私有缓存目录；调用者指定的目标在其外部。
pub(super) fn new_cache(root: &Path) -> io::Result<TransferJournal> {
    let cache = root.join("cache");
    let created = fs::DirBuilder::new().mode(0o700).create(&cache);
    created.map_err(|e| io::Error::new(e.kind(), format!("创建私有缓存 {}: {e}", cache.display())))?;
    Ok(TransferJournal::new(cache))
}

// 重启测试复用磁盘目录，但不能复用创建缓存时的日志对象。
pub(super) fn reopen_store(root: &Path) -> TransferJournal {
    TransferJournal::new(root.join("cache"))
}

// 直接修改夹具文件，刻意绕过生产日志的原子提交；失败时标出被改写的现场。
pub(super) fn write_fixture(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let path = path.as_ref();
    let result = fs::write(path, bytes);
    result.map_err(|e| io::Error::new(e.kind(), format!("写入测试文件 {}: {e}", path.display())))
}

// 移动目录不复制正文；重启后同名路径未必指向原来的目录身份。
pub(super) fn move_fixture(from: &Path, to: &Path) -> io::Result<()> {
    let result = fs::rename(from, to);
    result.map_err(|e| io::Error::new(e.kind(), format!("移动 {} 至 {}: {e}", from.display(), to.display())))
}

// 通过名字重新打开而不读取旧句柄，验证调用者在恢复结束后真正能看到的字节。
pub(super) fn assert_file_bytes(path: impl AsRef<Path>, expected: &[u8]) -> io::Result<()> {
    let path = path.as_ref();
    let actual = fs::read(path)?;
    assert_eq!(actual, expected, "{}", path.display());
    Ok(())
}

// 每例单独保有缓存、目标目录和文档中约定的 4+4+1 分块布局。
struct Fixture {
    _temp: tempfile::TempDir,
    db: TransferJournal,
    target: Target,
    stage: Stage,
    key: Generation,
    layout: RangeLayout,
}

// 单元测试在重读范围时不注入暂停；暂停与取消的崩溃窗口由进程夹具覆盖。
fn resume_file<'a>(stage: &'a Stage, manifest: Option<&'a ChunkManifest>) -> ResumeFile<'a> {
    ResumeFile { file: stage.file(), manifest, stop: &|| false }
}

impl Fixture {
    fn create_fixture() -> io::Result<Self> {
        Self::with_manifest(None)
    }

    fn with_manifest(manifest: Option<ChunkManifest>) -> io::Result<Self> {
        let temp = tempfile::tempdir()?;
        let db = new_cache(temp.path())?;
        let target = Target::anchor(&temp.path().join("payload"))?;
        // 模拟真实分配顺序，先登记目标占用，创建文件后才登记代号。
        let mut spec = DownloadSpec::new("https://example.test/resource", target.path());
        spec.sources.push("https://mirror.test/resource".into());
        spec.chunks = manifest;
        let task = db.reserve(&target, &spec, None)?;
        let stage = Stage::allocate(&target)?;
        let key = db.register_stage(Generation::initial(task), &stage)?;
        let layout = RangeLayout {
            source_index: 0,
            final_url: "https://example.test/resource".into(),
            strong_etag: Some("\"first\"".into()),
            length: 9,
            chunk_size: 4,
        };
        // 登记的长度含短尾块，不能按两个满块推断完成。
        db.begin_ranges(key, (&layout, spec.chunks.as_ref()))?;
        Ok(Self { _temp: temp, db, target, stage, key, layout })
    }

    fn commit_piece(&self, offset: u64, bytes: &[u8]) -> io::Result<bool> {
        // 像任务一样使用固定句柄定位写入，再提交检查点。
        self.stage.write_at(offset, bytes)?;
        self.db.checkpoint(self.key, self.stage.file(), Block { offset, bytes })
    }

    fn resume(&self) -> io::Result<RangeResume> {
        // 从磁盘读回日志和正文，确认量始终由实际有效记录推导。
        self.db.resume(self.key, resume_file(&self.stage, None))?.ok_or_else(|| io::Error::other("缺少测试布局"))
    }
}

/// 有未确认的真实文件字节也不能回报。乱序和相同回执只确认一次。
#[test]
fn checkpoints_are_idempotent_and_require_an_exact_block() -> io::Result<()> {
    let test = Fixture::create_fixture()?;
    // 预分配到准确长度并写过正文仍无法替代确认事务。
    test.stage.file().set_len(9)?;
    test.stage.write_at(0, b"abcd")?;
    assert!(test.resume()?.confirmed.is_empty());
    assert!(test.commit_piece(8, b"i")?);
    assert!(!test.commit_piece(8, b"i")?);
    assert!(test.commit_piece(4, b"efgh")?);
    assert!(test.commit_piece(1, b"b").is_err());
    assert_eq!(test.resume()?.confirmed, vec![4..8, 8..9]);
    Ok(())
}

/// 缩短和同长损坏能分别定位到块。未受影响的范围不受撤销事务干扰。
#[test]
fn dirty_or_missing_bytes_retract_only_the_affected_rows() -> io::Result<()> {
    let test = Fixture::create_fixture()?;
    assert!(test.commit_piece(0, b"abcd")?);
    assert!(test.commit_piece(4, b"efgh")?);
    assert!(test.commit_piece(8, b"i")?);
    // 给前两种损坏留下相同的文件身份。
    test.stage.write_at(1, b"x")?;
    test.stage.file().set_len(8)?;
    let restored = test.resume()?;
    assert_eq!(restored.confirmed.len(), 1);
    assert_eq!(restored.confirmed[0], 4..8);
    // 再查一次验证撤销已落盘。补齐块后可以重新确认。
    assert_eq!(test.resume()?.confirmed, restored.confirmed);
    assert!(test.commit_piece(0, b"abcd")?);
    assert!(test.commit_piece(8, b"i")?);
    assert_eq!(test.resume()?.confirmed, vec![0..4, 4..8, 8..9]);
    Ok(())
}

/// 一次事务撤销旧布局并登记替代文件。旧句柄不能给新代增加记录。
#[test]
fn switching_generation_rejects_late_receipts_and_keeps_target_held() -> io::Result<()> {
    let test = Fixture::create_fixture()?;
    assert!(test.commit_piece(0, b"abcd")?);
    let next_stage = Stage::allocate(&test.target)?;
    let next_key = test.db.register_stage(test.key, &next_stage)?;
    test.db.begin_ranges(next_key, (&test.layout, None))?;
    let spec = DownloadSpec::new("https://example.test/resource", test.target.path());
    assert!(test.db.reserve(&test.target, &spec, None).is_err());
    assert!(test.commit_piece(4, b"efgh").is_err());
    assert!(test.db.resume(next_key, resume_file(&test.stage, None)).is_err());
    // 旧代结束同样不能解开新代持有的目标。
    assert!(test.db.release(test.key, Phase::Cancelled).is_err());
    test.db.release(next_key, Phase::Cancelled)?;
    let replacement = test.db.reserve(&test.target, &spec, None)?;
    assert!(replacement > next_key.task);
    Ok(())
}

#[test]
fn only_trusted_chunks_allow_a_different_origin_without_rewriting() -> io::Result<()> {
    let test = Fixture::create_fixture()?;
    // 跨地址且弱 ETag 与同源强 ETag 是两种不同的证据。
    let next = RangeLayout { source_index: 1, final_url: "https://mirror.test/resource".into(), strong_etag: None, ..test.layout.clone() };
    // 弱标签、缺少标签，甚至同名强标签，都不能跨来源证明相同字节。
    for tag in [Some("W/\"first\"".into()), None, Some("\"first\"".into())] {
        let untrusted = RangeLayout { strong_etag: tag, ..next.clone() };
        assert!(test.db.begin_ranges(test.key, (&untrusted, None)).is_err());
    }
    // 清单将已有的第一个块绑定到内容；镜像是否带标签不再影响这个块。
    let manifest = ChunkManifest {
        length: 9,
        chunk_size: 4,
        hashes: [b"abcd".as_slice(), b"efgh".as_slice(), b"i".as_slice()].into_iter().map(super::super::integrity::hash_bytes).collect(),
    };
    let test = Fixture::with_manifest(Some(manifest.clone()))?;
    assert!(test.commit_piece(0, b"abcd")?);
    test.db.begin_ranges(test.key, (&next, Some(&manifest)))?;
    let saved = test.db.resume(test.key, resume_file(&test.stage, Some(&manifest)))?.unwrap();
    assert_eq!(saved.layout, next);
    assert_eq!(saved.confirmed.len(), 1);
    assert_eq!(saved.confirmed[0], 0..4);
    Ok(())
}

#[test]
fn a_valid_receipt_from_another_file_is_never_accepted_or_erased() -> io::Result<()> {
    let donor = Fixture::create_fixture()?;
    let victim = Fixture::create_fixture()?;
    assert!(donor.commit_piece(0, b"abcd")?);
    assert!(victim.commit_piece(0, b"abcd")?);
    // 让回执里的任务键与接收方一致，单独检验不同 inode 会阻止续传。
    let source_name = format!("block-{}-0.json", donor.key.number);
    let raw = fs::read(donor.db.dir(donor.key.task)?.join(source_name))?;
    let mut entry: serde_json::Value = serde_json::from_slice(&raw)?;
    entry["key"] = serde_json::to_value(victim.key)?;
    let receipt = serde_json::to_vec(&entry)?;
    let name = format!("block-{}-0.json", victim.key.number);
    let path = victim.db.dir(victim.key.task)?.join(name);
    write_fixture(&path, &receipt)?;
    assert!(victim.resume().is_err());
    assert_file_bytes(path, &receipt)?;
    let saved = donor.resume()?;
    assert_eq!(saved.confirmed.len(), 1);
    assert_eq!(saved.confirmed[0], 0..4);
    Ok(())
}
