//! 本机只替换选择指针。失败的候选不改变上次通过核验的活动快照。
use super::{Candidate, Distribution, Verified, invalid, read_bytes};
use crate::server::filesystem::{open_child, open_existing, user_home, write_at, write_new_at};
use crate::server::resource_version::ResourceVersion;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

const CONTROL: &str = ".SSMT4-Linux";
const DIRECTORY: &str = "runtime-updates";
const RECORD: &str = "selection.toml";

// 运行声明的选择存于默认控制目录，原安装目录及游戏数据保持独立。
pub(crate) fn open_store(create: bool) -> io::Result<Option<File>> {
    // 已选位置不会经用户可编辑的活动布局重定向。
    let home = user_home()?;
    let directory = if create {
        let base = open_child(&open_existing(&home)?, Path::new(CONTROL))?;
        open_child(&base, Path::new(DIRECTORY))?
    } else {
        match open_existing(&home.join(CONTROL).join(DIRECTORY)) {
            Ok(directory) => directory,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    };
    // 不要在同组或公共可写目录保存影响启动策略的选择记录。
    let metadata = directory.metadata()?;
    if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.mode() & 0o077 != 0 {
        return Err(invalid("Runtime 快照目录必须由当前用户独占"));
    }
    Ok(Some(directory))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
// 回滚只改变活动选择，历史最高版本仍是同步门禁。
pub(crate) struct State {
    schema: u32,
    pub(super) active: Option<String>,
    current: ResourceVersion,
    highest: ResourceVersion,
    previous: Option<Previous>,
    // 旧记录无修订序号。即使版号和选择回到原点，回滚前发出的票据也不能复用。
    #[serde(default)]
    revision: u64,
    content: Option<String>,
    blocked: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
// 空摘要表示上次使用程序随包版本。
struct Previous {
    digest: Option<String>,
    version: ResourceVersion,
}

impl State {
    pub(crate) fn load(dir: &File) -> io::Result<Option<Self>> {
        // 记录丢失表示首次选择，权限错误需保留。
        let raw = match read_bytes(dir, RECORD, 4096) {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let state: Self = toml::from_slice(&raw).map_err(io::Error::other)?;
        if state.schema != 1 || state.highest < state.current {
            return Err(invalid("Runtime 活动记录的格式或版本无效"));
        }
        for hash in [&state.content, &state.blocked].into_iter().flatten() {
            super::check_digest(hash)?;
        }
        Ok(Some(state))
    }

    // 活动摘要只定位正文，读回版本前仍需核对文件及选择记录。
    pub(crate) fn active_digest(&self) -> Option<&str> {
        self.active.as_deref()
    }

    // 保持只读探测，不因首次运行创建目录。
    pub(crate) fn selection(host: &Distribution) -> io::Result<(Option<State>, Option<Verified>)> {
        if !host.configured() {
            return Ok((None, None));
        }
        let Some(dir) = open_store(false)? else { return Ok((None, None)) };
        let Some(state) = State::load(&dir)? else { return Ok((None, None)) };
        // 当前版本与随包版号相同也可能已切换快照。
        let candidate = state.selected(&dir, host)?;
        Ok((Some(state), candidate))
    }

    // 启动、展示和增量更新共用同一份选择。回滚到随包内容时允许没有活动摘要。
    pub(crate) fn selected(&self, dir: &File, host: &Distribution) -> io::Result<Option<Verified>> {
        if self.current < host.version() || (self.current == host.version() && self.active_digest().is_none()) {
            return Ok(None);
        }
        let digest = self.active_digest().ok_or_else(|| invalid("Runtime 活动记录缺少快照摘要"))?;
        let candidate = Candidate::read(dir, digest, host)?;
        self.confirm(&candidate)?;
        Ok(Some(candidate))
    }

    pub(crate) fn current(&self) -> ResourceVersion {
        self.current
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn held(&self, release: &Verified) -> bool {
        // 旧版回滚未保存内容摘要，无法区分最高版本中的各次修订，仍需用户主动确认。
        let legacy = self.blocked.is_none() && self.current < self.highest && release.version == self.highest;
        legacy || self.blocked.as_ref() == Some(&release.content)
    }

    pub(crate) fn permits_version(&self, version: ResourceVersion) -> bool {
        version >= self.highest
    }

    // 回执同时能说明当前窗口与下次启动的选择是否相同。
    pub(crate) fn pending_restart(&self, installed: ResourceVersion) -> bool {
        let Some(selection) = std::env::var_os(super::SELECTION_ENV) else {
            return false;
        };
        let pinned = selection.to_str().and_then(super::session::release_pin);
        let next = self.active.as_deref().filter(|_| self.current >= installed);
        pinned != next
    }

    pub(crate) fn can_rollback(&self) -> bool {
        self.previous.is_some()
    }

    pub(crate) fn confirm(&self, release: &Verified) -> io::Result<()> {
        if self.content.as_ref().is_some_and(|value| value != &release.content)
            || self.current != release.version
            || self.active_digest() != Some(release.digest.as_str())
        {
            return Err(invalid("Runtime 活动记录与快照版本或摘要不一致"));
        }
        Ok(())
    }

    fn new(host: &Distribution) -> Self {
        Self {
            schema: 1,
            active: None,
            current: host.version(),
            highest: host.version(),
            previous: None,
            revision: 0,
            content: None,
            blocked: None,
        }
    }

    // 单次原子替换同时提交选择、回滚点和最高版本。
    fn save(&mut self, dir: &File) -> io::Result<()> {
        self.revision = self.revision.checked_add(1).ok_or_else(|| invalid("Runtime 选择记录修订号超出范围"))?;
        let bytes = toml::to_string(self).map_err(io::Error::other)?;
        write_at(dir, RECORD.as_ref(), |file| file.write_all(bytes.as_bytes()))
    }

    pub(crate) fn publish(dir: &File, host: &Distribution, (release, revision, manual): (Verified, u64, bool)) -> io::Result<Self> {
        // 在同一锁内重读版本门禁，暂停的旧预览不能覆盖后来提交的内容。
        dir.lock()?;
        let mut current = Self::load(dir)?.unwrap_or_else(|| Self::new(host));
        current.check_target(&release, revision)?;
        let held = current.held(&release);
        if held && !manual {
            return Err(invalid("该 Runtime 内容已手动回滚，请单独确认重新应用"));
        }
        Self::retain(dir, host, &release)?;
        // 保留同版回滚的内容摘要，普通资源发生变化时也不能重新装回它。
        if held || release.version > current.highest {
            current.blocked = None;
        }
        current.content = Some(release.content);
        current.remember_previous(host, release.digest);
        current.highest = release.version;
        current.current = release.version;
        current.save(dir)?;
        Ok(current)
    }

    // 在锁内检查修订号，防止进行中的普通同步覆盖刚刚完成的回滚。
    fn check_target(&self, release: &Verified, revision: u64) -> io::Result<()> {
        if self.revision != revision {
            return Err(invalid("Runtime 选择已改变，请重新检测"));
        }
        if !self.permits_version(release.version) || self.content.as_ref() == Some(&release.content) {
            return Err(invalid("Runtime 候选低于已同步版本或内容未改变"));
        }
        Ok(())
    }

    // 资源树恢复可先确保正文已同步，正式状态仍由 publish 原子提交。
    pub(crate) fn retain(dir: &File, host: &Distribution, release: &Verified) -> io::Result<()> {
        release.require_host(host)?;
        retain_candidate(dir, host, release)
    }

    // 已被新程序版本覆盖的历史状态应回到新的随包快照。
    fn remember_previous(&mut self, host: &Distribution, digest: String) {
        let previous = self.active.replace(digest);
        self.previous = Some(if self.current >= host.version() {
            Previous { digest: previous, version: self.current }
        } else {
            Previous { digest: None, version: host.version() }
        });
    }

    // 同版可以回滚到另一份快照，指向自己或指向未来版本的回滚点无效。
    fn restore_previous(
        &mut self,
        dir: &File,
        host: &Distribution,
        (digest, version): (&String, ResourceVersion),
    ) -> io::Result<ResourceVersion> {
        let release = Candidate::read(dir, digest, host)?;
        if version != release.version || release.version > self.current || self.active.as_ref() == Some(digest) {
            return Err(invalid("Runtime 上次快照的版本与记录不一致"));
        }
        self.content = Some(release.content);
        Ok(release.version)
    }

    fn block_current(&mut self, dir: &File, host: &Distribution) {
        // 即使活动文件损坏，新记录仍可由独立保存的内容摘要屏蔽该次自动更新。
        self.blocked = self.content.take().or_else(|| {
            let digest = self.active_digest()?;
            // 旧格式若连当前正文也无法读取，保留最高版号的保守拦截，不能阻断离线恢复。
            let previous_content = Candidate::read(dir, digest, host);
            previous_content.ok().map(|release| release.content)
        });
    }

    // 回滚重新核验上一份快照，摘要或版本不匹配时保留当前记录。
    pub(crate) fn rollback(dir: &File, host: &Distribution) -> io::Result<Self> {
        dir.lock()?;
        let mut state = Self::load(dir)?.ok_or_else(|| invalid("Runtime 没有已登记的同步版本"))?;
        let previous = state.previous.take().ok_or_else(|| invalid("Runtime 没有可恢复的上次版本"))?;
        state.block_current(dir, host);
        let previous_digest = previous.digest.filter(|_| previous.version >= host.version());
        state.current = match &previous_digest {
            Some(digest) => state.restore_previous(dir, host, (digest, previous.version))?,
            None => host.version(),
        };
        // 只修改选择，任何历史正文均保留。
        state.active = previous_digest;
        state.highest = state.highest.max(state.current);
        state.save(dir)?;
        Ok(state)
    }
}

// 交付正文先独立保留，指针提交失败后可以复用完整且身份相同的候选。
fn retain_candidate(dir: &File, host: &Distribution, release: &Verified) -> io::Result<()> {
    let name = format!("{}.toml", release.digest);
    let saved = write_new_at(dir, name.as_ref(), |file| file.write_all(&release.record));
    if saved.as_ref().is_err_and(|error| error.kind() == io::ErrorKind::AlreadyExists) {
        return Candidate::read(dir, &release.digest, host).map(|_| ());
    }
    saved
}
