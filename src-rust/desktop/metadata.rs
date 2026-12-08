//! 托管与独立窗口共用一次原生引导。档案隔离与业务库可用性分别交付。
use super::startup::Outcome;
use serde::Serialize;
use serde_json::Value;
use ssmt4_linux::metadata::Session;
use std::{
    fs::{self, File, Permissions},
    io::{self, BufRead, Write},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Stdio},
};
use tempfile::TempDir;

#[derive(Serialize)]
// Electron 必须在取得单实例锁和打开 Chromium 档案之前消费此协议。
#[serde(rename_all = "camelCase")]
pub(super) struct Handshake {
    pub session_id: String,
    pub mode: &'static str,
    pub profile: PathBuf,
    needs_attention: bool,
    resource_missing: bool,
    pub(super) database_ready: bool,
    pub(super) observe_browser: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_issue: Option<&'static str>,
    // 已写入报告的异常由下一次校验更新；仅独立的桌面引导失败留在 reason。
    report_attention: bool,
    reason: Option<String>,
}

// 临时档案及关闭回执留到本轮真正退出。
pub(crate) struct Round {
    session: Option<Session>,
    pub(super) hello: Handshake,
    profile: Option<File>,
    directory: TempDir,
}

impl Handshake {
    fn start(session: &mut Session, directory: &TempDir) -> io::Result<(Self, Option<File>)> {
        let report_attention = session.recovery();
        let mut reason = None;
        let (database_ready, state) = bootstrap_state(session, &mut reason)?;
        // 只有原档案不可用才给 Chromium 临时路径，与其他业务源无关。
        let (profile, held, mode) = match session.desktop_profile() {
            Ok((profile, directory)) => (profile, Some(directory), "normal"),
            Err(error) => {
                add_reason(&mut reason, &error);
                (isolated_profile(directory)?, None, "recovery")
            }
        };
        // 发布可信基线前，必须先完成这轮原生引导及档案路径核对。
        if !state.is_null()
            && let Err(error) = session.initialized(state["resourceBusy"] != true)
        {
            report_bootstrap_error(session, &mut reason, &error);
        }
        Ok((
            Self {
                session_id: session.id().to_owned(),
                mode,
                profile,
                needs_attention: state["pending"] == true || state["error"].is_string(),
                resource_missing: state["resourceMissing"] == true,
                database_ready,
                observe_browser: mode == "normal" && session.observes_browser(),
                profile_issue: None,
                report_attention,
                reason,
            },
            held,
        ))
    }

    fn without_layout(directory: &TempDir, error: io::Error) -> io::Result<Self> {
        // 布局未获授权时只授予临时窗口，不猜测默认业务目录。
        Ok(Self {
            session_id: uuid::Uuid::new_v4().to_string(),
            mode: "recovery",
            profile: isolated_profile(directory)?,
            needs_attention: false,
            resource_missing: false,
            database_ready: false,
            observe_browser: false,
            profile_issue: None,
            report_attention: false,
            reason: Some(error.to_string()),
        })
    }
}

fn bootstrap_state(session: &mut Session, reason: &mut Option<String>) -> io::Result<(bool, Value)> {
    let mut reply = Vec::new();
    let (database_ready, state) = ssmt4_linux::desktop_bootstrap(session, &mut reply);
    if let Err(error) = state {
        report_bootstrap_error(session, reason, &error);
        return Ok((database_ready, Value::Null));
    }
    Ok((database_ready, serde_json::from_slice(&reply)?))
}

fn report_bootstrap_error(session: &mut Session, reason: &mut Option<String>, error: &io::Error) {
    // 恢复库不可写时也要将同一个引导错误带给维护页。
    add_reason(reason, error);
    let _reported = session.bootstrap_error(error);
}

fn add_reason(reason: &mut Option<String>, error: &io::Error) {
    if let Some(reason) = reason {
        reason.push('；');
        reason.push_str(&error.to_string());
    } else {
        *reason = Some(error.to_string());
    }
}

fn isolated_profile(directory: &TempDir) -> io::Result<PathBuf> {
    // 用本轮私有父目录，杜绝与真档案或其他隔离窗口共用。
    let profile = directory.path().join("profile");
    fs::create_dir(&profile)?;
    Ok(profile)
}

impl Round {
    pub(crate) fn start_round() -> io::Result<Self> {
        let directory = tempfile::Builder::new().prefix("ssmt4-session-").permissions(Permissions::from_mode(0o700)).tempdir()?;
        let (session, hello, profile) = match Session::start_for_window() {
            Ok(mut session) => {
                let (hello, profile) = Handshake::start(&mut session, &directory)?;
                (Some(session), hello, profile)
            }
            // 固定布局打不开时，不能尝试用默认路径重建原业务数据。
            Err(e) => (None, Handshake::without_layout(&directory, e)?, None),
        };
        Ok(Self { session, hello, profile, directory })
    }

    pub(crate) fn prepare_window(&mut self) -> io::Result<()> {
        let Some(original) = &self.profile else { return Ok(()) };
        // 同一个 0700 父目录内的空挂载点也可作为救援档案；公开原路径不再交给窗口。
        let view = isolated_profile(&self.directory)?;
        // 挂载验证失败也使用这个空目录，不用再尝试另一个可能含旧数据的位置。
        self.hello.profile = view;
        // 不同挂载视图中的 Chromium 不共享 PID 空间。原目录本身的内核锁只允许一个可写窗口。
        let problem = match original.try_lock() {
            Ok(()) if profile_view_works(original, &self.hello.profile)? => return Ok(()),
            Ok(()) => {
                original.unlock()?;
                "dataRecovery.reason.profileViewUnavailable"
            }
            Err(std::fs::TryLockError::WouldBlock) => "dataRecovery.reason.profileInUse",
            Err(std::fs::TryLockError::Error(error)) => {
                add_reason(&mut self.hello.reason, &error);
                "dataRecovery.reason.profileViewUnavailable"
            }
        };
        self.profile = None;
        self.hello.mode = "recovery";
        self.hello.observe_browser = false;
        self.hello.profile_issue = Some(problem);
        Ok(())
    }

    pub(super) fn window_command(&self, runtime: &std::ffi::OsStr) -> io::Result<Command> {
        let Some(original) = &self.profile else { return Ok(Command::new(runtime)) };
        let mut command = ssmt4_linux::profile_view(original.try_clone()?, &self.hello.profile);
        command.arg(runtime);
        Ok(command)
    }
    pub(super) fn closed_file(&self) -> PathBuf {
        // 监督进程自己持有临时目录，其他轮次的同名文件不能充当回执。
        self.directory.path().join("closed")
    }
    pub(crate) fn finish_window(self, success: bool, stopped: bool) -> io::Result<Outcome> {
        let closed = match fs::read(self.closed_file()) {
            Ok(v) => v == self.hello.session_id.as_bytes(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        // 子进程异常与没有收到 closed 是独立失败，任一发生都保留未正常退出标记。
        let verified = self.hello.database_ready && self.hello.observe_browser;
        self.finish(success && closed)?;
        if !success {
            return Ok(Outcome::Failed);
        }
        if verified && closed {
            return Ok(Outcome::Clean);
        }
        Ok(if stopped || !verified { Outcome::Interrupted } else { Outcome::Failed })
    }
    fn finish(self, clean: bool) -> io::Result<()> {
        // 只有成功打开的原生会话拥有可结清的脏标记；临时会话绝不能代签。
        match self.session {
            Some(s) => s.finish_shutdown(clean && self.hello.observe_browser),
            None => Ok(()),
        }
    }
}

fn profile_view_works(original: &File, view: &std::path::Path) -> io::Result<bool> {
    // 仅尝试挂载，不启动 Chromium；只有可独立访问的私有视图才交给窗口。
    let checked = ssmt4_linux::profile_view(original.try_clone()?, view).arg("/bin/true").stdin(Stdio::null()).status();
    Ok(checked.is_ok_and(|status| status.success()))
}

/// EOF/非法指令不补写 clean；写端必须在页面、下载和日志都结束后发送明确的 closed。
pub(crate) fn helper(args: &[std::ffi::OsString], input: impl BufRead, mut out: impl Write) -> io::Result<()> {
    if !args.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "会话助手不接受参数"));
    }
    let round = Round::start_round()?;
    serde_json::to_writer(&mut out, &round.hello)?;
    out.write_all(b"\n")?;
    // Electron 等到首行才选择档案；不先刷新就会与后面的关闭回执互相等待。
    out.flush()?;
    let mut line = Vec::new();
    // 单行协议只有一个合法确认词；限制读取长度，超长输入直接按坏回执处理。
    input.take(8).read_until(b'\n', &mut line)?;
    match line.as_slice() {
        b"closed\n" => round.finish(true),
        b"" => round.finish(false),
        _ => {
            round.finish(false)?;
            Err(io::Error::other("无效的元数据会话结束指令"))
        }
    }
}
