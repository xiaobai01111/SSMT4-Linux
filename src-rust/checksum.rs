//! 安装证据、位置绑定和恢复对象共享同一小写 SHA-256 表示；不一次读入大型原件。
use sha2::{Digest, Sha256};
use std::io::{self, Read};

pub(crate) const DIGITS: &[u8; 16] = b"0123456789abcdef";
pub(crate) fn hex(bytes: impl AsRef<[u8]>) -> String {
    let bytes = bytes.as_ref();
    let mut result = String::with_capacity(2 * bytes.len());
    hex_into(bytes, &mut result);
    result
}
// 重用调用者的分配，但不保留旧摘要的任何前缀；位置见证和对象名使用完全相同的表示。
pub(crate) fn hex_into(bytes: &[u8], out: &mut String) {
    out.clear();
    for &b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 15) as usize] as char);
    }
}
/// 允许调用者把字节接在已有的身份字段之后，与读入边界无关。
pub(crate) fn update(mut input: impl Read, hash: &mut Sha256) -> io::Result<()> {
    let mut buf = [0; 32 * 1024];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        hash.update(&buf[..n]);
    }
}
