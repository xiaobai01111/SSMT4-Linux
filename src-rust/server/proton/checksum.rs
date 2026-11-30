//! GitHub 通常在资产元数据中给出 SHA-256，Forgejo 的发布附件也可使用 SHA-512 校验文件。
use crate::server::game_install::progress::{Meter, Report, Stage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use std::{fs::File, io, os::unix::fs::FileExt};

#[derive(Deserialize, Serialize)]
#[serde(try_from = "String")]
pub(super) struct Checksum(String);

impl TryFrom<String> for Checksum {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        // 摘要宽度同时区分 SHA-256 和 SHA-512；
        // 冻结清单只保存规范的小写十六进制。
        if matches!(text.len(), 64 | 128) && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(Self(text.to_ascii_lowercase()));
        }
        Err("上游安装包的校验摘要无效")
    }
}

impl Checksum {
    /// 下载服务可在原子发布前检查 SHA-256，其他算法留给安装器。
    pub(super) fn sha256(&self) -> Option<[u8; 32]> {
        self.bytes()
    }

    // 十六进制长度同时标识算法，调用者请求其他宽度时返回空值。
    fn bytes<const N: usize>(&self) -> Option<[u8; N]> {
        if self.0.len() != N * 2 {
            return None;
        }
        let mut bytes = [0; N];
        for (index, byte) in bytes.iter_mut().enumerate() {
            let start = index * 2;
            *byte = u8::from_str_radix(&self.0[start..start + 2], 16).ok()?;
        }
        Some(bytes)
    }

    pub(super) fn matches(&self, file: &File, size: u64, report: Report<'_>) -> io::Result<bool> {
        // 上游提供的是完整归档的长度，截断或带有尾随数据的缓存都要重新下载。
        if file.metadata()?.len() != size {
            return Ok(false);
        }
        let mut meter = Meter::start(report, Stage::VerifyingMedia, (Some(1), Some(size)));
        let checked = if let Some(expected) = self.sha256() {
            digest::<Sha256>(file, size, &mut meter)?[..] == expected
        } else {
            let actual: [u8; 64] = digest::<Sha512>(file, size, &mut meter)?.into();
            Some(actual) == self.bytes()
        };
        meter.add(u64::from(checked), 0);
        meter.flush();
        Ok(checked)
    }
}

// SHA-256 和 SHA-512 使用同一套定位读取；解包器接手同一 FD 时偏移仍为零。
fn digest<D: Digest>(file: &File, size: u64, meter: &mut Meter<'_>) -> io::Result<sha2::digest::Output<D>> {
    let mut hash = D::new();
    let mut buffer = [0; 65536];
    let mut offset = 0;
    while offset < size {
        let count = (size - offset).min(buffer.len() as u64) as usize;
        file.read_exact_at(&mut buffer[..count], offset)?;
        hash.update(&buffer[..count]);
        offset += count as u64;
        meter.add(0, count as u64);
    }
    Ok(hash.finalize())
}
