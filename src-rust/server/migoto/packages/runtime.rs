//! 分件运行库用一份版本收据发布独立 DLL。复用下载中心的文件句柄和原子目录发布。

use super::{PackagePlan, archive, artifacts, invalid, plan::Attachment, sources::overtone};
use crate::server::task_cache::{local_child, open_record};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

impl PackagePlan {
    // 冻结的整组身份也用于恢复验证。成员信息只从按版本保留的发行记录读取。
    pub(super) fn overtone(version: &str) -> io::Result<Self> {
        let source = artifacts::native()?;
        let pin = overtone::release(version)?.pin()?;
        Ok(Self {
            source: source.into(),
            repo: String::new(),
            version: pin.version,
            published_at: pin.published_at,
            zip: Attachment { name: source.into(), size: pin.size, sha256: Some(pin.sha256) },
            manifest: None,
            download_url: None,
            runtime_sha256: None,
            asset_pattern: None,
        })
    }
}

pub(super) fn check_addon_payload(payload: &File) -> io::Result<()> {
    // 这里只检查关键路径的归属；会话在复制真正要交付的文件时核对运行时摘要。
    let [library, seed, data] = artifacts::addon_files()?;
    for name in [library, seed] {
        open_record(payload, name.as_ref())?.ok_or_else(|| invalid(format!("已下载的插件包缺少 {name}。")))?;
    }
    local_child(payload, data.as_ref()).map(drop)
}

pub(super) fn verify(payload: &File, version: &str) -> io::Result<()> {
    // 在账本锁外复核缓存正文，不能仅凭完成历史解锁部署。
    let plan = PackagePlan::overtone(version)?;
    for (index, name) in artifacts::files()?.into_iter().enumerate() {
        let mut file = open_record(payload, name.as_ref())?.ok_or_else(|| invalid(format!("{} 缓存缺少 {name}。", plan.source)))?;
        plan.verify(index, &mut file)?;
    }
    Ok(())
}

// 只复制约定的文件，不解包、不调用安装器。对实际落盘的文件复核，三件齐备后才发布目录。
pub(super) fn stage(files: &Path, plan: &PackagePlan, members: Vec<File>) -> io::Result<()> {
    fs::create_dir(files)?;
    for (index, (name, input)) in artifacts::files()?.into_iter().zip(members).enumerate() {
        let mut out = File::options().read(true).write(true).create_new(true).open(files.join(name))?;
        // 最多多读一个字节，让长度检查也能识别比登记内容更长的文件。
        io::copy(&mut input.take(plan.member(index)?.size + 1), &mut out)?;
        plan.verify(index, &mut out)?;
        out.sync_all()?;
    }
    archive::sync_directories(files)
}
