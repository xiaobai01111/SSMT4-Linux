//! 用真实 ZIP 和日志验证发布顺序、崩溃残留及读取边界。

use super::{
    bundle::{self, MEMBER_COUNT, Source},
    list, open_private,
    tests::{assert_windowed_tail, dated, fixture_dir, gzip_fixture, history_record, part, private_fixture, tail, windowed_log},
};
use crate::server::filesystem::FileMark;
use rustix::fs::{FlockOperation, flock};
use std::{
    fs::{self, File},
    io::{self, Seek},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

// 固定的合法名称与发布生成的随机名称区分开，用于可控的重复或损坏归档。
const SECOND_ZIP_NAME: &str = "logs-[01234567-89ab-4def-8123-456789abcdef].zip";

fn sources(dir: &File, path: &Path) -> io::Result<Vec<Source>> {
    (1..=MEMBER_COUNT as u32)
        .map(|i| {
            let name = part(i);
            // 一个分片跨过两个历史窗口上限，一个为空，其余短分片也必须压缩。
            let text = match i {
                1 => windowed_log(),
                2 => String::new(),
                _ => format!("{}\n", history_record(&format!("分片 {i}"))),
            };
            dated(&path.join(&name), text.as_bytes(), UNIX_EPOCH + Duration::from_secs(u64::from(i)))?;
            // 发布夹具也走实际的 inode 校验与独占锁，确保覆盖删除前的身份检查。
            let (file, _) = open_private(dir, &name).expect("应能打开刚创建的待归档日志");
            flock(&file, FlockOperation::LockExclusive)?;
            let mark = FileMark::capture(&file)?;
            Ok(Source { name, file, mark })
        })
        .collect()
}

fn archives(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(bundle::is_name) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

fn assert_bad_index(path: &Path, len: usize, case: &str) {
    let file = File::open(path).expect("应能打开索引已损坏的 ZIP 夹具");
    assert!(bundle::members(&file, len as u64).is_err(), "ZIP 索引必须拒绝{case}");
}

#[test]
fn zip_preserves_all_names_and_history_windows() -> io::Result<()> {
    let (tmp, dir) = fixture_dir()?;
    let path = tmp.path();
    let sources = sources(&dir, path)?;
    let first = &sources[0].name;
    let expected = tail(&dir, first)?;
    assert_windowed_tail(&expected);
    let mut reserved = 0;
    bundle::publish(&dir, &sources, |bytes| {
        reserved = bytes;
        // 容量检查时原件完整、最终归档名尚不存在。
        assert!(sources.iter().all(|source| path.join(&source.name).exists()));
        assert!(archives(path)?.is_empty());
        Ok(())
    })?;
    let packs = archives(path)?;
    assert_eq!(packs.len(), 1);
    let meta = fs::metadata(&packs[0])?;
    // 预留量必须是实际压缩大小；归档时间由最新的原件决定。
    assert_eq!(meta.len(), reserved);
    assert_eq!(meta.modified()?, UNIX_EPOCH + Duration::from_secs(MEMBER_COUNT as u64));
    let original = fs::read(&packs[0])?;
    let archived = File::open(&packs[0]).expect("应能打开已发布的 ZIP");
    let mut zip = zip::ZipArchive::new(archived)?;
    assert_eq!(zip.len(), MEMBER_COUNT);
    assert!(sources.iter().all(|source| zip.index_for_name(&source.name).is_some() && !path.join(&source.name).exists()));
    let mut raw = String::new();
    io::Read::read_to_string(&mut zip.by_name(first)?, &mut raw)?;
    assert!(raw.contains("fixture-legacy-nuxt-bare") && raw.contains("fixture-legacy-argv"));
    // 空分片保留目录项；旧的 gzip 查询名也能映射到 ZIP 成员。
    assert_eq!(tail(&dir, first)?, expected);
    let readback = fs::read(&packs[0])?;
    assert_eq!(readback, original);
    assert!(tail(&dir, &sources[1].name)?.is_empty());
    assert_eq!(tail(&dir, &format!("{first}.gz"))?, expected);

    // 模拟归档后崩溃留下普通文件、旧 gzip 或重复 ZIP；历史仍只出现一次。
    let plain_row = history_record("明文副本");
    private_fixture(&path.join(first), format!("{plain_row}\n"))?;
    let second = &sources[1].name;
    let gzip = format!("{second}.gz");
    let gzip_row = history_record("旧归档副本");
    gzip_fixture(&path.join(&gzip), &format!("{gzip_row}\n"))?;
    fs::copy(&packs[0], path.join(SECOND_ZIP_NAME))?;
    let names = list(&dir)?;
    assert_eq!(names.len(), MEMBER_COUNT);
    assert!(names.contains(first) && names.contains(&gzip) && !names.contains(second));
    // 同一分片有多个副本时，明文与旧 gzip 均优先于 ZIP。
    assert_eq!(tail(&dir, first)?, [plain_row]);
    assert_eq!(tail(&dir, second)?, [gzip_row]);
    Ok(())
}

#[test]
fn zip_never_deletes_unpublished_or_replaced_sources() -> io::Result<()> {
    let (tmp, dir) = fixture_dir()?;
    let path = tmp.path();
    let sources = sources(&dir, path)?;
    let first = path.join(&sources[0].name);
    let saved = path.join("保留的原件");
    // 拒绝预留应丢弃暂存文件；随后模拟另一个程序换入同名文件。
    let refused = bundle::publish(&dir, &sources, |_| Err(io::ErrorKind::StorageFull.into()));
    assert_eq!(refused.expect_err("拒绝预留必须中止发布").kind(), io::ErrorKind::StorageFull);
    assert_eq!(fs::read_dir(path)?.count(), MEMBER_COUNT);
    // 首次尝试已经读到末尾；复用描述符时先回到原件起点。
    for source in &sources {
        (&source.file).rewind()?;
    }
    let replaced = bundle::publish(&dir, &sources, |_| {
        let moved = fs::rename(&first, &saved);
        moved.expect("应能模拟另一个进程移走原件");
        private_fixture(&first, "不属于归档的文件\n")
    });
    // 归档可以已经发布，但清理不得删除同名的替换文件或未处理的原件。
    assert!(replaced.is_err(), "清理必须检测到原件已被替换");
    assert_eq!(archives(path)?.len(), 1);
    assert_eq!(fs::read_to_string(first)?, "不属于归档的文件\n");
    assert!(saved.exists());
    assert!(sources.iter().all(|source| path.join(&source.name).exists()));
    Ok(())
}

#[test]
fn zip_rejects_bad_index_and_crc_without_hiding_other_history() -> io::Result<()> {
    let (tmp, dir) = fixture_dir()?;
    let path = tmp.path();
    let sources = sources(&dir, path)?;
    bundle::publish(&dir, &sources, |_| Ok(()))?;
    let mut packs = archives(path)?;
    let good = packs.pop().expect("首次发布应生成一个归档");
    let bad = path.join(SECOND_ZIP_NAME);
    let mut bytes = fs::read(&good).expect("应能读取未损坏的 ZIP 夹具");
    // 测试生成的 ZIP 无注释，末尾 22 字节就是中央目录结束记录。
    let end = bytes.len() - 22;
    let intact = bytes.clone();
    let central = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().expect("目录偏移应占四字节")) as usize;
    bytes[end + 12..end + 16].copy_from_slice(&u32::MAX.to_le_bytes());
    private_fixture(&bad, &bytes)?;
    assert_bad_index(&bad, bytes.len(), "越界的目录长度");
    bytes[end + 12..end + 16].copy_from_slice(&intact[end + 12..end + 16]);
    // 两个计数字段同步减少，排除单纯因字段不一致导致的拒绝。
    bytes[end + 8] -= 1;
    bytes[end + 10] -= 1;
    let written = fs::write(&bad, &bytes);
    written.expect("应能覆盖损坏 ZIP 的索引夹具");
    assert_bad_index(&bad, bytes.len(), "少报的目录条目数");
    // 无效归档不能掩盖另一包中相同名称的有效分片。
    assert_eq!(list(&dir)?.len(), MEMBER_COUNT);

    // 两种头中的 CRC 一起修改，通过目录校验但必须在真正读取时被拒绝。
    bytes = intact;
    bytes[14] ^= 1;
    bytes[central + 16] ^= 1;
    let written = fs::write(&good, &bytes);
    written.expect("应能写入 CRC 损坏的归档");
    assert_eq!(tail(&dir, &sources[0].name).expect_err("必须拒绝 CRC 损坏的成员").kind(), io::ErrorKind::InvalidData);
    assert_eq!(tail(&dir, &sources[2].name)?, [history_record("分片 3")]);
    Ok(())
}
