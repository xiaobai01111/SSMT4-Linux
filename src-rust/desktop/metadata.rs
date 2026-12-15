//! 托管与独立窗口共用一次原生引导。档案隔离与业务库可用性分别交付。
use super::startup::Outcome;
use serde::Serialize;
use serde_json::Value;
use ssmt4_linux::metadata::Session;
use std::{
    fs::{self, Permissions},
    io::{self, BufRead, Write},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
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
    // 只交付本轮是否已固定声明，较大的正文单独从本轮业务通道读取。
    pub(super) runtime_snapshot: bool,
    // 校验失败时仍可正常开窗，通过资源维护页修复选取。
    runtime_unavailable: bool,
    pub(super) database_ready: bool,
    pub(super) observe_browser: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_issue: Option<&'static str>,
    // 已写入报告的异常由下一次校验更新；仅独立的桌面引导失败留在 reason。
    report_attention: bool,
    reason: Option<String>,
}

// 会话持有正式档案的锁；临时档案与关闭回执活到本轮真正退出。
pub(crate) struct Round {
    session: Option<Session>,
    pub(super) hello: Handshake,
    // 持有临时目录直到窗口进程及档案会话退出。
    _directory: TempDir,
    closed: std::cell::Cell<bool>,
}

impl Handshake {
    fn start(session: &mut Session, directory: &TempDir) -> io::Result<Self> {
        let report_attention = session.recovery();
        let mut reason = None;
        let (database_ready, state) = bootstrap_state(session, &mut reason)?;
        // 只有原档案不可用才给 Chromium 临时路径，与其他业务源无关。
        let (profile, mode, profile_issue) = match session.desktop_profile() {
            Ok(profile) => (profile, "normal", None),
            Err(error) => {
                let problem = if error.kind() == io::ErrorKind::WouldBlock {
                    "dataRecovery.reason.profileInUse"
                } else {
                    "dataRecovery.reason.profileViewUnavailable"
                };
                add_reason(&mut reason, &error);
                (isolated_profile(directory)?, "recovery", Some(problem))
            }
        };
        let runtime_snapshot = database_ready && mode == "normal";
        if runtime_snapshot {
            legacy_runtime_warning(&mut reason);
        }
        // 发布可信基线前，必须先完成这轮原生引导及档案路径核对。
        if !state.is_null()
            && let Err(error) = session.initialized(state["resourceBusy"] != true)
        {
            report_bootstrap_error(session, &mut reason, &error);
        }
        Ok(Self {
            session_id: session.id().to_owned(),
            mode,
            profile,
            needs_attention: state["pending"] == true || state["error"].is_string(),
            resource_missing: state["resourceMissing"] == true,
            runtime_snapshot,
            runtime_unavailable: false,
            database_ready,
            observe_browser: mode == "normal" && session.observes_browser(),
            profile_issue,
            report_attention,
            reason,
        })
    }

    pub(super) fn runtime_unavailable(&mut self, error: &io::Error) {
        // 资源错误不改变数据库状态。保留窗口业务入口供查看错误与发起回滚。
        self.runtime_snapshot = false;
        self.runtime_unavailable = true;
        self.needs_attention = true;
        add_reason(&mut self.reason, error);
    }

    fn without_layout(directory: &TempDir, error: io::Error) -> io::Result<Self> {
        // 布局未获授权时只授予临时窗口，不猜测默认业务目录。
        Ok(Self {
            session_id: uuid::Uuid::new_v4().to_string(),
            mode: "recovery",
            profile: isolated_profile(directory)?,
            needs_attention: false,
            resource_missing: false,
            runtime_snapshot: false,
            runtime_unavailable: false,
            database_ready: false,
            observe_browser: false,
            profile_issue: None,
            report_attention: false,
            reason: Some(error.to_string()),
        })
    }
}

// 旧无签名指针只用于诊断，普通窗口继续固定可信的随包资源。
fn legacy_runtime_warning(reason: &mut Option<String>) {
    match ssmt4_linux::runtime_legacy_warning() {
        Ok(Some(message)) => add_reason(reason, &io::Error::other(message)),
        Ok(None) => (),
        Err(error) => add_reason(reason, &error),
    }
}

fn bootstrap_state(session: &mut Session, reason: &mut Option<String>) -> io::Result<(bool, Value)> {
    let mut reply = Vec::new();
    let (database_ready, state) = ssmt4_linux::desktop_bootstrap(session, &mut reply);
    if let Err(error) = state {
        report_bootstrap_error(session, reason, &error);
        // 引导报告失败不等于业务库未打开，仍保留已探测到的库状态。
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
        let (session, hello) = match Session::start_for_window() {
            Ok(mut session) => {
                let hello = Handshake::start(&mut session, &directory)?;
                (Some(session), hello)
            }
            // 固定布局打不开时，不能尝试用默认路径重建原业务数据。
            Err(e) => (None, Handshake::without_layout(&directory, e)?),
        };
        Ok(Self { session, hello, _directory: directory, closed: std::cell::Cell::new(false) })
    }

    pub(super) fn acknowledge_close(&self) {
        self.closed.set(true);
    }

    pub(crate) fn finish_window(self, success: bool, stopped: bool) -> io::Result<Outcome> {
        let closed = self.closed.get();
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

/// EOF/非法指令不补写 clean；写端必须在页面、下载和日志都结束后发送明确的 closed。
pub(crate) fn helper(args: &[std::ffi::OsString], input: impl BufRead, mut out: impl Write) -> io::Result<()> {
    if !args.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "会话助手不接受参数"));
    }
    let mut round = Round::start_round()?;
    round.hello.runtime_snapshot = false;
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

#[cfg(test)]
mod tests;
