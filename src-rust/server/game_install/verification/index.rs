//! 正式目录的小型清单不含介质 URL。每行独立，记录只为已知的游戏本体文件授权。

use super::{Member, cancelled, files::Verifier, invalid};
use crate::server::game_install::registry::Installed;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write},
};

// 两端施加同一上限；玩家改坏的索引不能令解析器按游戏正文大小分配内存。
pub(in crate::server::game_install) const LIMIT: u64 = 512 * 1024 * 1024;
const LINE: usize = 1024 * 1024;
use crate::checksum::{DIGITS, hex};
pub(super) type Header<'a> = (i64, &'a str, &'a str);

// 生成索引与复制认证快照使用同一计数规则；整段写入失败绝不返回部分摘要。
struct Signed<W> {
    output: W,
    hash: Sha256,
    length: u64,
}
impl<W: Write> Signed<W> {
    fn new(output: W) -> Self {
        Self { output, hash: Sha256::new(), length: 0 }
    }
    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        // 先核对累计上限，保证超长行不会只写一半再报错。
        if bytes.len() as u64 > LIMIT - self.length {
            return Err(invalid("游戏校验清单超出限额"));
        }
        self.output.write_all(bytes)?;
        self.hash.update(bytes);
        self.length += bytes.len() as u64;
        Ok(())
    }
    fn finish(mut self) -> io::Result<String> {
        // 这是校验清单摘要，不是同步凭据；发布者另负责文件落盘。
        self.output.flush()?;
        Ok(hex(self.hash.finalize()))
    }
}

pub(in crate::server::game_install) fn matches_hex(bytes: &[u8], expected: &str) -> bool {
    // 比较标准小写十六进制字节，不为每次认证分配摘要字符串。
    bytes.iter().flat_map(|&b| [DIGITS[(b >> 4) as usize], DIGITS[(b & 15) as usize]]).eq(expected.bytes())
}

pub(in crate::server::game_install) struct IndexWriter<'a> {
    out: Signed<BufWriter<&'a mut File>>,
    row: Vec<u8>,
}
impl<'a> IndexWriter<'a> {
    pub fn start(file: &'a mut File, header: Header<'_>) -> io::Result<Self> {
        // 文件第一行绑定任务编号、游戏标识与冻结计划摘要，剩余行才解释为成员。
        let mut writer = Self { out: Signed::new(BufWriter::new(file)), row: Vec::new() };
        writer.line(&header)?;
        Ok(writer)
    }

    fn line(&mut self, value: &impl Serialize) -> io::Result<()> {
        // 在复用的行缓冲中一次序列化。哈希与磁盘得到完全相同的字节（包括换行）。
        self.row.clear();
        serde_json::to_writer(&mut self.row, value)?;
        self.row.push(b'\n');
        self.out.append(&self.row)
    }
    pub fn member(&mut self, row: Member<'_>) -> io::Result<()> {
        // 路径已经过 Windows 正文校验，没有需要 JSON 转义的引号、反斜杠或控制字符。
        if row.0.len() > LINE - 256 {
            return Err(invalid("游戏文件名超出校验清单限额"));
        }
        self.line(&row)
    }
    pub fn finish(self) -> io::Result<String> {
        self.out.finish()
    }
}

// 在解释路径前完成认证。匿名临时文件给出同一串已验字节，原地改写或替换正式索引
// 不会让第二遍解析变成对未认证名称的访问；内存开销不随百万行清单增长。
fn authenticated(input: &File, digest: &str, stop: &dyn Fn() -> bool) -> io::Result<File> {
    let mut copy = tempfile::tempfile()?;
    let mut signed = Signed::new(&mut copy);
    // 多读一字节才能分辨恰好达到上限和超过上限的输入。
    let mut reader = input.take(LIMIT + 1);
    let mut buffer = [0; 64 * 1024];
    loop {
        cancelled(stop)?;
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        signed.append(&buffer[..n])?;
    }
    if signed.finish()? != digest {
        return Err(invalid("安装校验清单已更改，与登记摘要不符"));
    }
    copy.rewind()?;
    Ok(copy)
}

fn next(r: &mut impl BufRead, bytes: &mut Vec<u8>) -> io::Result<bool> {
    // 缓冲区的容量仅由最长合法记录决定，并不随文件总数累积。
    // 复用同一行缓冲，读取限额在分配和反序列化之前生效。
    bytes.clear();
    let n = r.take(LINE as u64 + 1).read_until(b'\n', bytes)?;
    if n > LINE {
        return Err(invalid("校验清单记录超出限额"));
    }
    Ok(n != 0)
}

pub(super) fn inspect(input: (&File, &str), record: &Installed, check: &mut Verifier<'_>) -> io::Result<u64> {
    let file = authenticated(input.0, input.1, check.stop)?;
    inspect_verified(BufReader::new(file), record, |member| check.member(member))
}

pub(super) fn inspect_bytes((bytes, digest): (&[u8], &str), record: &Installed, check: &mut Verifier<'_>) -> io::Result<u64> {
    // SQLite 返回的内联字节已独占，认证后直接解析，不重写临时文件。
    // 写回磁盘只用于固定外置来源，不是解析 JSONL 的必要步骤。
    cancelled(check.stop)?;
    if !matches_hex(&Sha256::digest(bytes), digest) {
        return Err(invalid("安装校验清单已更改，与登记摘要不符"));
    }
    inspect_verified(bytes, record, |member| check.member(member))
}

pub(in crate::server::game_install) fn check_evidence(file: &File, record: &Installed) -> io::Result<()> {
    inspect_verified(BufReader::new(file), record, |Member(path, _, sum)| {
        use super::member::Sum;
        use crate::server::game_install::manifest;
        manifest::validate_path(path.strip_prefix("C:/").unwrap_or(path))?;
        let valid = match sum {
            Sum::Sha256(hash) => manifest::hex(hash, 64),
            Sum::Md5(hash) => manifest::hex(hash, 32),
        };
        if !valid {
            return Err(invalid("校验原件内文件摘要无效"));
        }
        Ok(())
    })
    .map(|_| ())
}

fn prefix_member(record: &Installed, member: Member<'_>, seen: &mut bool) -> io::Result<()> {
    if !member.0.starts_with("C:/") {
        return Ok(());
    }
    // 认证整份清单并不赋予遍历 Prefix 的权限；只认登记入口的一条 SHA-256。
    if member.0 != record.entry || *seen || !matches!(member.2, super::Sum::Sha256(_)) {
        return Err(invalid("校验清单包含未获授权的前缀成员"));
    }
    record.validate_entry()?;
    *seen = true;
    Ok(())
}

fn inspect_verified(
    mut r: impl BufRead,
    record: &Installed,
    mut member_check: impl FnMut(Member<'_>) -> io::Result<()>,
) -> io::Result<u64> {
    let mut bytes = Vec::new();
    next(&mut r, &mut bytes)?;
    // 即使字节摘要有效，也不能把另一个安装的已签清单拿来验证当前根。
    let header: Header<'_> = serde_json::from_slice(&bytes)?;
    if header != (record.job_id, &record.game_id, &record.plan_sha256) {
        return Err(invalid("校验清单不属于此安装"));
    }
    let mut count = 0;
    let mut saw_prefix = false;
    while next(&mut r, &mut bytes)? {
        let member: Member<'_> = serde_json::from_slice(&bytes)?;
        prefix_member(record, member, &mut saw_prefix)?;
        member_check(member)?;
        count += 1;
    }
    if record.prefix_entry().is_some() != saw_prefix {
        return Err(invalid("校验清单缺少已登记的前缀入口"));
    }
    if count == 0 {
        return Err(invalid("校验清单没有游戏文件"));
    }
    Ok(count)
}
