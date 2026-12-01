//! 校验的授权来自成功登记及同一正式根的收据，不从当前安装树、线上新版或用户给的路径生成基线。

mod files;
mod index;
mod member;
#[cfg(test)]
mod tests;

use super::{
    deploy,
    installed_metadata::{self, Contents},
    manifest::{self, Install, Plan},
    registry::{self, Installed},
};
pub(super) use crate::checksum::{hex, hex_into};
use crate::server::{download::object_identity, filesystem::UserDirs, task_cache};
use files::Verifier;
pub(super) use index::check_evidence;
pub(super) use index::{IndexWriter, LIMIT, matches_hex};
pub(super) use member::{Member, Sum};
use std::{fs::File, io, path::Path};

pub(crate) const INDEX: &str = ".ssmt4-integrity.jsonl";
fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

// 关闭窗口或宿主时，工人应在当前读取块末尾释放 FD 和存储租约。
fn cancelled(stop: &dyn Fn() -> bool) -> io::Result<()> {
    if stop() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "游戏文件校验已停止"));
    }
    Ok(())
}

struct Site {
    // 核验完成前持有三份句柄，以便比较结束时重新解析出的对象身份。
    root: File,
    game: File,
    drive: Option<File>,
    receipt: File,
}
impl Site {
    fn locate(record: &Installed) -> io::Result<Self> {
        manifest::validate_folder(&record.folder)?;
        if record.job_id <= 0 {
            return Err(invalid("校验需要有效的安装任务编号"));
        }
        // 查询路径只从活动布局和已登记的目录名构成，不创建断开的数据盘或游戏目录。
        let data = UserDirs::current()?.open_data_dir()?;
        let games = task_cache::local_child(&data, "Game".as_ref())?;
        let root = task_cache::local_child(&games, record.job_id.to_string().as_ref())?;
        // 先核对登记收据，再打开安装器或解包器曾写入的本体目录。
        let receipt = registry::verified_receipt(&root, record)?;
        let game = task_cache::local_child(&root, record.folder.as_ref())?;
        let drive = if record.prefix_entry().is_some() {
            record.validate_entry()?;
            let prefix = task_cache::local_child(&root, super::layout::PREFIX.as_ref())?;
            Some(task_cache::local_child(&prefix, "drive_c".as_ref())?)
        } else {
            None
        };
        Ok(Self { root, receipt, game, drive })
    }

    fn check(&self, record: &Installed) -> io::Result<()> {
        let other = Self::locate(record)?;
        // 迁移租约在上层持有；仍拒绝扫描途中记录、目录或收据被人工换绑。
        for (a, b) in [(&self.root, &other.root), (&self.game, &other.game), (&self.receipt, &other.receipt)] {
            if object_identity(a)? != object_identity(b)? {
                return Err(invalid("校验期间安装位置或收据已改变"));
            }
        }
        if self.drive.as_ref().map(object_identity).transpose()? != other.drive.as_ref().map(object_identity).transpose()? {
            return Err(invalid("校验期间受管 Prefix 已改变"));
        }
        Ok(())
    }
}

fn legacy_plan(record: &Installed) -> io::Result<Plan> {
    let data = UserDirs::current()?.open_data_dir()?;
    // 旧缓存缺失是不可核验的证据，打开过程不创建缓存目录。
    let task = task_cache::local_child(&data, "cache".as_ref())
        .and_then(|cache| task_cache::local_child(&cache, record.job_id.to_string().as_ref()));
    // 只使用由数据库中 plan_sha256 认证的旧计划；遗失时不能给现有损坏文件重新签名。
    task.and_then(|dir| Plan::load(&dir, &record.plan_sha256))
        .map_err(|e| io::Error::new(e.kind(), format!("旧安装没有完整校验基线，原冻结计划不可用：{e}")))
}

fn check_plan(record: &Installed, source: Option<Contents>, check: &mut Verifier<'_>) -> io::Result<u64> {
    // 只有登记确实没有清单时才使用同一代冻结计划；不能用计划替代已损坏的清单。
    let sha = &record.plan_sha256;
    let plan = match source {
        Some(Contents::Bytes(bytes)) => Plan::read_verified(bytes.as_slice(), sha),
        Some(Contents::File(file)) => Plan::read_verified(&file, sha),
        None => legacy_plan(record),
    }?;
    if plan.game_id != record.game_id || plan.folder != record.folder {
        return Err(invalid("旧计划不属于此安装"));
    }
    // 仅直接文件模式的来源资产同时是安装产物；容器条目需要新式索引。
    if !matches!(plan.install, Install::Files {}) {
        return Err(invalid("此旧安装没有完整产物校验基线；安装介质或单个入口摘要不能校验整棵游戏树"));
    }
    for a in &plan.assets {
        check.member(a.into())?;
    }
    Ok(plan.assets.len() as u64)
}

fn check_baseline(
    (digest, source): (Option<String>, Option<Contents>),
    root: &File,
    context: (&Installed, &mut Verifier<'_>),
) -> io::Result<u64> {
    let (record, check) = context;
    match digest {
        Some(digest) => inspect_index((source, &digest), root, (record, check)),
        None => check_plan(record, source, check),
    }
}

fn inspect_index(
    (source, digest): (Option<Contents>, &str),
    root: &File,
    (record, check): (&Installed, &mut Verifier<'_>),
) -> io::Result<u64> {
    // 未迁移的老登记才从正式根直接读；此路径不能掩盖持久副本的错误。
    match source {
        Some(Contents::File(file)) => index::inspect((&file, digest), record, check),
        Some(Contents::Bytes(bytes)) => index::inspect_bytes((&bytes, digest), record, check),
        None => {
            let file = deploy::regular(root, Path::new(INDEX)).map_err(|e| io::Error::new(e.kind(), format!("打开安装校验清单：{e}")))?;
            index::inspect((&file, digest), record, check)
        }
    }
}

pub(crate) fn verify(record: &Installed, (stop, progress): (&dyn Fn() -> bool, &mut dyn FnMut() -> io::Result<()>)) -> io::Result<u64> {
    // 查询必须匹配指定任务的成功登记。NULL 只表示旧安装，绝不因索引损坏而偷偷降级。
    cancelled(stop)?;
    let site = Site::locate(record)?;
    let proof = installed_metadata::verification(record, &site.root)?;
    let mut check = Verifier::new(&site.game, stop);
    check.drive = site.drive.as_ref();
    check.progress = Some(progress);
    check.overlay = super::rules::Applied::load(&site.root, record)?;
    // 先验证规则产物和原件备份，否则账本不能授权从备份位置读取。
    if let Some(state) = &check.overlay {
        state.verify(&site.game)?;
    }
    let count = check_baseline(proof, &site.root, (record, &mut check))?;
    // 所有文件散列都来自同一个固定根；交回结果前也确认该根仍是对玩家可见的安装。
    site.check(record)?;
    Ok(count)
}
