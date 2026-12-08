//! 更新持有独立缓存号；冻结选择与完整安装计划共同绑定到原目录。

use super::{PAYLOAD, invalid};
use crate::{
    checksum::hex,
    server::{
        download::object_identity,
        filesystem::{storage_volume, write_new_at},
        task_cache as cache,
    },
};
use rustix::fs::{Mode, mkdirat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Write},
    path::Path,
};

pub(super) const NAME: &str = "update-media.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record<A = Vec<usize>> {
    pub id: i64,
    pub task: [u8; 16],
    pub payload: [u8; 16],
    // Some 标识已预留的子区间；只有无需联网的更新才能省略它。
    pub first: Option<i64>,
    pub plan_sha: String,
    pub assets: A,
}

impl Record {
    pub(super) fn load(id: i64, task: &File) -> io::Result<(Self, File)> {
        let file = cache::open_record(task, NAME.as_ref())?.ok_or_else(|| invalid("缺少外部更新介质凭据"))?;
        Ok((Self::decode_record(id, task, &file)?, file))
    }

    fn decode_record(id: i64, task: &File, file: &File) -> io::Result<Self> {
        let record: Self = serde_json::from_reader(BufReader::new(file))?;
        // 同卷改号只在核对时解释；旧字节仍属于子传输摘要，不能随盘面重写。
        if record.id != id || !storage_volume::matches_packed(task, record.task)? {
            return Err(invalid("外部更新任务缓存已换绑"));
        }
        record.range_end()?;
        Ok(record)
    }

    // 子日志必须同时绑定选中的原始下标，不能借完整计划授权未选介质。
    pub(super) fn member_digest(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.plan_sha.as_bytes());
        hash.update(self.task);
        hash.update(self.payload);
        hash.update(self.first.unwrap_or(0).to_le_bytes());
        // 逐项散列可避免另分配一份大型选择表来计算子回执绑定值。
        for index in &self.assets {
            hash.update(index.to_le_bytes());
        }
        hex(hash.finalize())
    }
}

impl<A: AsRef<[usize]>> Record<A> {
    fn range_end(&self) -> io::Result<i64> {
        match (self.first, self.assets.as_ref().len()) {
            (None, 0) => Ok(self.id),
            (Some(first), count) if first > self.id => cache::range_end(first, count, true),
            _ => Err(invalid("外部更新介质编号与冻结选择不符")),
        }
    }
}

// 顶层缓存名只是定位；核对调用者已经固定的目录才能创建任务凭据。
pub(super) fn activate(root: &Path, (id, task): (i64, &File), (sha, assets, first): (&str, &[usize], Option<i64>)) -> io::Result<()> {
    let (_, current) = cache::open_task(root, id)?;
    let identity = object_identity(task)?;
    if object_identity(&current)? != identity {
        return Err(invalid("外部更新任务缓存已换绑"));
    }
    // 必须独占创建介质目录，不能因同名目录存在而把旧内容纳入更新任务。
    mkdirat(task, PAYLOAD, Mode::RWXU)?;
    let payload = cache::local_child(task, PAYLOAD.as_ref())?;
    let record = Record { id, task: identity, payload: object_identity(&payload)?, first, plan_sha: sha.into(), assets };
    record.range_end()?;
    // 计划由宿主先同步，发布此提交点后恢复才会接受其子任务。
    write_new_at(task, NAME.as_ref(), |file| {
        let mut output = BufWriter::new(file);
        serde_json::to_writer(&mut output, &record)?;
        output.flush()
    })
}

// 缓存高水位遗失时仍要保留已分配但尚未创建传输日志的子编号。
pub(crate) fn media_high_water(id: i64, task: &File) -> io::Result<i64> {
    let Some(file) = cache::open_record(task, NAME.as_ref())? else { return Ok(id) };
    Record::decode_record(id, task, &file)?.range_end()
}
