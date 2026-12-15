//! 首次启用固定档案时保留原件；验证完成的暂存目录先登记，再原子发布。
//! 旧档案只作为升级输入，运行中的档案不再跟随活动数据盘。
use super::{
    identity::{PROFILE_DIR, Profile, ProfileBinding, binding_key, profile_identity, same_attachment, verify_existing_records},
    rebuild::{held, probe, save_held},
};
use crate::server::{
    filesystem::{UserDirs, descriptor, open_child, open_existing, storage_base, volume},
    metadata::{
        fixed::Store,
        invalid, plan,
        scan::{save, state},
        sql,
    },
    task_cache::local_child,
};
use rusqlite::Connection;
use rustix::fs::{RenameFlags, renameat_with};
use std::{
    fs::{File, Permissions},
    io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};
use tempfile::TempDir;

const STAGE: &str = "browserFixedProfileStage";
const PREFIX: &str = ".profile-import-";

pub(crate) fn root() -> io::Result<PathBuf> {
    // 开发环境不接受生产的 XDG 覆盖，避免调试窗口访问正式档案。
    let base = storage_base()?;
    let xdg = if crate::development_resources().is_some() { None } else { std::env::var_os("XDG_DATA_HOME") };
    // XDG 的相对路径无效；上级跳转也不能作为档案位置。
    let data = xdg
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && !path.components().any(|part| part == Component::ParentDir))
        .unwrap_or_else(|| base.join(".local/share"));
    Ok(data.join("ssmt4-linux"))
}

// 登记先于改名；启动中断后，只允许续用这一次已校验的副本。
pub(super) fn configured(db: &Connection) -> io::Result<bool> {
    Ok(state::<String>(db, STAGE)?.is_some())
}

pub(crate) fn has_fixed_browser_profile() -> io::Result<bool> {
    Ok(Store::existing()?.map(|store| configured(&store.db)).transpose()?.unwrap_or(false))
}

// 缺少父目录时逐级创建；打开已有位置不得经过符号链接。
fn ensure_directory(path: &Path) -> io::Result<File> {
    match open_existing(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or(e)?;
            let leaf = path.file_name().ok_or_else(|| invalid("Chromium 档案父目录无效"))?;
            open_child(&ensure_directory(parent)?, Path::new(leaf))
        }
        result => result,
    }
}

pub(super) fn open(store: &mut Store, can_initialize: bool) -> io::Result<Profile> {
    let path = root()?;
    // 只要已完成暂存，即使旧数据盘不在线也能继续发布。
    if let Some(stage) = state::<String>(&store.db, STAGE)? {
        return publish(store, &path, &stage);
    }
    // 旧档案的恢复计划在原位置结算，不转移尚未兑现的授权。
    if !can_initialize || plan::pending(&store.db)? {
        return Err(invalid("Chromium 旧档案尚未完成迁移核验"));
    }
    let name = prepare(store, &path)?;
    publish(store, &path, &name)
}

fn prepare(store: &mut Store, path: &Path) -> io::Result<String> {
    let source = legacy_source(store)?;
    let (target, inode) = empty_target(path)?;
    let stage = tempfile::Builder::new().prefix(PREFIX).permissions(Permissions::from_mode(0o700)).tempdir_in(descriptor(&target))?;
    // 复制返回的旧目录锁要持有到新档案登记完成，而不只是最后一次读取。
    let copied = source.as_ref().map(|profile| copy(store, profile, stage.path())).transpose()?;
    record_stage(store, (&target, inode), (stage, copied))
}

fn legacy_source(store: &Store) -> io::Result<Option<(Profile, bool)>> {
    let dirs = UserDirs::current()?;
    let root = dirs.open_data_dir()?;
    let unbound = ProfileBinding::load(&root, &store.db, &store.objects)?.expected.is_none();
    // 曾绑定过的旧档案缺失不是新安装，不能用空目录替代。
    match Profile::active(&dirs.data_dir(), &root) {
        Ok(profile) => Ok(Some((profile, unbound))),
        Err(e) if e.kind() == io::ErrorKind::NotFound && unbound => Ok(None),
        Err(e) => Err(e),
    }
}

fn empty_target(path: &Path) -> io::Result<(File, u64)> {
    let target = ensure_directory(path)?;
    let metadata = target.metadata()?;
    if metadata.uid() != rustix::process::getuid().as_raw() || metadata.mode() & 0o022 != 0 {
        return Err(invalid("Chromium 固定目录不属于用户或允许其他用户写入"));
    }
    // 首次导入不接管既有档案，也不能把权限或类型错误当成空位置。
    match local_child(&target, PROFILE_DIR.as_ref()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((target, metadata.ino())),
        Err(e) => Err(e),
        Ok(_) => Err(invalid("Chromium 固定目录已有档案，不会覆盖")),
    }
}

fn record_stage(store: &mut Store, (target, inode): (&File, u64), (stage, source): (TempDir, Option<LegacyCopy>)) -> io::Result<String> {
    let staged_dir = File::open(stage.path())?;
    let name = stage.path().file_name().and_then(|name| name.to_str()).ok_or_else(|| invalid("Chromium 迁移暂存名无效"))?.to_owned();
    let volume = volume::identify(target)?;
    let identity = profile_identity(&volume, staged_dir.metadata()?.ino());
    if source.is_none() {
        // 没有旧目录仍需核对可信记录，不能把原有数据视为已删除。
        let candidate = Profile::staged(stage.path().into(), identity.clone(), staged_dir.try_clone()?);
        verify_existing_records(store, &candidate, true)?;
    }
    staged_dir.sync_all()?;
    target.sync_all()?;
    // 只有已经校验并同步的目录才进入恢复库。中断后不能重新领用同名旧档案。
    let tx = store.db.transaction().map_err(sql)?;
    save(&tx, &binding_key(&volume, inode), &identity)?;
    if let Some((_, heads)) = &source {
        save_held(&tx, &identity, heads)?;
    }
    save(&tx, STAGE, &name)?;
    // 提交返回错误时也可能已落盘，保留暂存供下次精确核对。
    drop(stage.keep());
    tx.commit().map_err(sql)?;
    Ok(name)
}

type LegacyCopy = (File, Vec<(String, String, i64)>);

fn copy(store: &Store, (profile, unbound): &(Profile, bool), destination: &Path) -> io::Result<LegacyCopy> {
    let source = profile.open_handoff()?;
    source.try_lock().map_err(io::Error::from)?;
    profile.check_binding(store)?;
    verify_existing_records(store, profile, *unbound)?;
    probe::copy_archive(&source, destination)?;
    // 复制读取的是持有的目录；结束时仍需确认它没有脱离原位置。
    profile.verify_handoff()?;
    Ok((source, held(&store.db, profile)?))
}

fn publish(store: &Store, path: &Path, stage: &str) -> io::Result<Profile> {
    let profile = match Profile::locate(path) {
        Ok(profile) => profile,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            publish_stage(store, path, stage)?;
            Profile::locate(path)?
        }
        Err(e) => return Err(e),
    };
    // 正常重开和续作都要核对同一条索引绑定，拒绝名字被其他目录占用。
    profile.require_binding(store)?;
    Ok(profile)
}

fn publish_stage(store: &Store, path: &Path, stage: &str) -> io::Result<()> {
    // 原子改名是唯一切换点；若已启用的档案后来缺失，不重抄旧卷上的历史数据。
    if !stage.starts_with(PREFIX) || Path::new(stage).file_name().and_then(|n| n.to_str()) != Some(stage) {
        return Err(invalid("Chromium 迁移暂存名无效"));
    }
    let root = open_existing(path)?;
    let directory = local_child(&root, stage.as_ref())?;
    let expected = ProfileBinding::load(&root, &store.db, &store.objects)?.expected;
    let actual = profile_identity(&volume::identify(&root)?, directory.metadata()?.ino());
    // 用持有的父目录发布，但活动路径也必须仍指向该父目录。
    if expected.as_deref() != Some(actual.as_str()) || !same_attachment(&root, &open_existing(path)?)? {
        return Err(invalid("Chromium 迁移暂存目录已改变"));
    }
    renameat_with(&root, stage, &root, PROFILE_DIR, RenameFlags::NOREPLACE)?;
    root.sync_all()
}
