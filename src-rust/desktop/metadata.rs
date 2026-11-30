//! 托管与独立窗口共用一次原生引导。异常窗口的临时档案不参与原档案的校验。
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
    reason: Option<String>,
}

// 正常与受限窗口都持有这一轮的临时目录，直到实际退出，不因交付握手而提前清理。
pub(crate) struct Round {
    session: Option<Session>,
    pub(super) hello: Handshake,
    directory: TempDir,
}

impl Handshake {
    fn normal(session: &mut Session) -> io::Result<Self> {
        if session.recovery() {
            return Err(io::Error::other(session.reason().to_owned()));
        }
        // 初始化失败要先向原生会话登记原因；即使原因写不进固定库，受限窗口仍报告原错误。
        let (profile, state) = bootstrap(session).inspect_err(|e| {
            let _reported = session.bootstrap_error(e);
        })?;
        Ok(Self {
            session_id: session.id().to_owned(),
            mode: "normal",
            profile,
            needs_attention: state["pending"] == true || !state["error"].is_null(),
            resource_missing: state["resourceMissing"] == true,
            reason: session.other_sessions().then(|| "其他会话仍在使用存储目录".into()),
        })
    }

    fn restricted(session_id: String, directory: &TempDir, error: io::Error) -> io::Result<Self> {
        // 损坏或缺失的原档案不交给 Chromium，只在私有会话目录创建空档案。
        let profile = directory.path().join("profile");
        fs::create_dir(&profile)?;
        Ok(Self { session_id, mode: "recovery", profile, needs_attention: false, resource_missing: false, reason: Some(error.to_string()) })
    }
}

impl Round {
    pub(crate) fn start_round() -> io::Result<Self> {
        let directory = tempfile::Builder::new().prefix("ssmt4-session-").permissions(Permissions::from_mode(0o700)).tempdir()?;
        let (session, hello) = match Session::start() {
            Ok(mut session) => {
                let hello = Handshake::normal(&mut session).or_else(|e| Handshake::restricted(session.id().to_owned(), &directory, e))?;
                (Some(session), hello)
            }
            // 固定库打不开时仍应能解释故障；临时标识只用于本轮窗口关闭回执。
            Err(e) => (None, Handshake::restricted(uuid::Uuid::new_v4().to_string(), &directory, e)?),
        };
        Ok(Self { session, hello, directory })
    }
    pub(crate) fn recovery(&self) -> bool {
        self.hello.mode == "recovery"
    }
    pub(super) fn closed_file(&self) -> PathBuf {
        // 监督进程自己持有临时目录，其他轮次的同名文件不能充当回执。
        self.directory.path().join("closed")
    }
    pub(crate) fn finish_window(self, success: bool) -> io::Result<()> {
        let closed = match fs::read(self.closed_file()) {
            Ok(v) => v == self.hello.session_id.as_bytes(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        // 子进程异常与没有收到 closed 是独立失败，任一发生都保留未正常退出标记。
        self.finish(success && closed)
    }
    fn finish(self, clean: bool) -> io::Result<()> {
        // 只有成功打开的原生会话拥有可结清的脏标记；临时会话绝不能代签。
        match self.session {
            Some(s) => s.finish_shutdown(clean),
            None => Ok(()),
        }
    }
}

fn bootstrap(s: &mut Session) -> io::Result<(PathBuf, Value)> {
    let mut reply = Vec::new();
    ssmt4_linux::storage_bootstrap(&mut reply)?;
    let state = serde_json::from_slice(&reply)?;
    let profile = ssmt4_linux::desktop_profile()?;
    // 只有资源和实际档案位置都已确认，才允许此会话充当正常运行的写者。
    s.initialized()?;
    Ok((profile, state))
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
