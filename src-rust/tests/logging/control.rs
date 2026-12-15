//! 验证活动写者把同一批单行文本交给终端、历史和实时接口。

use super::*;
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    io::{BufRead, BufReader, Lines},
    os::unix::fs::{PermissionsExt, symlink},
    process::{Child, ChildStdin, ChildStdout},
};

// 同一对标准流按序传输握手和回执，命令失败不应被误认成无数据的成功请求。
struct Control {
    input: ChildStdin,
    replies: Lines<BufReader<ChildStdout>>,
}

#[derive(Deserialize)]
struct Page {
    next: u64,
    events: Vec<String>,
}

impl Control {
    fn next_reply(&mut self) -> io::Result<Value> {
        let line = self.replies.next().ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "写者未给出诊断回执"))??;
        serde_json::from_str(&line).map_err(io::Error::other)
    }

    fn exchange(&mut self, action: &str, args: Value) -> io::Result<Value> {
        writeln!(self.input, "{}", json!({"v":2,"action":action,"args":args}))?;
        self.next_reply()
    }

    // flush 等操作返回 null，但缺少 value 字段并不是合法的空回执。
    fn accepted<T: DeserializeOwned>(&mut self, action: &str, args: Value) -> io::Result<T> {
        let mut reply = self.exchange(action, args)?;
        if reply["ok"] != true {
            return Err(io::Error::other(format!("写者拒绝 {action}：{reply}")));
        }
        let value = reply.as_object_mut().and_then(|fields| fields.remove("value"));
        let value = value.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("{action} 回执缺少 value")))?;
        serde_json::from_value(value).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("{action} 回执格式无效：{error}")))
    }

    // 回执成功只表示处理完批次；测试也要确认目标事件确实入队。
    fn submit(&mut self, events: &[Value]) -> io::Result<()> {
        let counts: Value = self.accepted("batch", json!({"events":events}))?;
        assert_eq!(counts, json!({"accepted":events.len(),"dropped":0}));
        Ok(())
    }
}

// 各次启动复用同一个临时用户目录，但不继承上次写者的内存状态。
fn start_writer(home: &Path) -> io::Result<(Child, Control)> {
    let mut child = command(home).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let input = child.stdin.take().ok_or_else(|| io::Error::other("日志写者缺少输入管道"))?;
    let stdout = child.stdout.take().ok_or_else(|| io::Error::other("日志写者缺少回执管道"))?;
    let mut control = Control { input, replies: BufReader::new(stdout).lines() };
    assert_eq!(control.next_reply()?["v"], 2);
    Ok((child, control))
}

#[test]
fn live_history_and_terminal_share_the_same_lines() -> TestResult {
    let home = tempfile::tempdir()?;
    let (child, mut control) = start_writer(home.path())?;
    let expected = inspect_live_and_history(&mut control)?;
    // 关闭控制流触发会话排空，再比较终端、磁盘和活动写者返回的记录。
    drop(control);
    let output = child.wait_with_output()?;
    assert!(output.status.success(), "{output:?}");
    let saved = saved_session(home.path(), &output)?;
    assert!(saved.lines().filter(|line| line.contains("after_viewer")).eq([expected.as_str()]), "{saved}");
    Ok(())
}

#[test]
fn external_batch_rejects_bad_rows_without_hiding_neighbors() -> TestResult {
    let home = tempfile::tempdir()?;
    let (child, mut control) = start_writer(home.path())?;
    let first = game_output("batch-first");
    let last = game_output("batch-last");
    let mut forged = game_output("batch-forged");
    forged["source"] = json!("rust");
    // 页面 INFO 可以写入，但不能用模块名冒充同名游戏来源。
    control.submit(&[game_output("frontend-owned")])?;
    let wrong_source = control.exchange("externalBatch", json!({"events":[first],"source":"rust"}))?;
    // 禁止在封套上改来源；无效命令不能影响随后合法批次的帧边界。
    assert_eq!(wrong_source["code"], "INVALID");
    let too_many = control.exchange("externalBatch", json!({"events":vec![first.clone(); 65]}))?;
    assert_eq!(too_many["code"], "INVALID");

    // 非法字符串与字段级错误各拒收一条，也不能藏掉后面的合法记录。
    let command = json!({"v":2,"action":"externalBatch","args":{"events":[first,forged,game_output("bad-unicode"),last]}});
    writeln!(control.input, "{}", command.to_string().replace("bad-unicode", r"\uD800"))?;
    assert_eq!(control.next_reply()?, json!({"ok":true,"value":{"accepted":2,"dropped":0,"rejected":2}}));
    drop(control);
    let output = child.wait_with_output()?;
    assert!(output.status.success(), "{output:?}");
    let saved = saved_session(home.path(), &output)?;
    let game: Vec<_> = saved.lines().filter_map(|line| line.split_once("INFO [graphics.dxvk] ").map(|(_, message)| message)).collect();
    assert_eq!(game, ["batch-first", "batch-last"]);
    assert!(saved.contains("INFO [frontend] frontend-owned"));
    Ok(())
}

fn game_output(message: &str) -> Value {
    json!({"module":"graphics.dxvk","event":"output","level":"INFO","message":message})
}

fn inspect_live_and_history(writer: &mut Control) -> io::Result<String> {
    // 开窗边界也排除已经接收、尚未分发的旧消息。
    writer.submit(&[entry("ERROR", "before_viewer")])?;
    let after: u64 = writer.accepted("liveStart", json!({}))?;
    // 原始原因、关联号和重复计数在三端一致。
    let mut visible = entry("WARNING", "after_viewer");
    visible["cause"] = json!("Cookie: fixture-session");
    visible["operationId"] = json!("01234567-89ab-4def-8123-456789abcdef");
    // 同一批入队，不依赖多次往返赶上重复窗口。
    writer.submit(&[visible.clone(), visible.clone(), visible])?;
    // flush 等待两端输出，历史读取得到的不能是仍在队列中的记录。
    writer.accepted::<()>("flush", json!({}))?;
    let page: Page = writer.accepted("livePage", json!({"after":after}))?;
    let [line]: [String; 1] = page
        .events
        .try_into()
        .map_err(|events: Vec<String>| io::Error::new(io::ErrorKind::InvalidData, format!("实时窗口应仅有一行：{events:?}")))?;
    assert!(
        line.ends_with(r"WARNING [frontend] after_viewer：Cookie: fixture-session [诊断 01234567-89ab-4def-8123-456789abcdef] | a\nb *3"),
        "{line}"
    );
    // 关闭再打开只重置可见队列，不重置同一写者的游标。
    writer.accepted::<()>("liveStop", json!({}))?;
    let reopened_at: u64 = writer.accepted("liveStart", json!({}))?;
    assert_eq!(reopened_at, page.next);
    let reopened: Page = writer.accepted("livePage", json!({"after":after}))?;
    assert!(reopened.events.is_empty(), "{:?}", reopened.events);
    check_saved(writer, &line)?;
    Ok(line)
}

fn check_saved(writer: &mut Control, line: &str) -> io::Result<()> {
    let [name]: [String; 1] = writer.accepted("logFiles", json!({}))?;
    let saved: Vec<String> = writer.accepted("logFile", json!({"name":name}))?;
    let matching = saved.iter().map(String::as_str).filter(|row| row.contains("after_viewer"));
    assert!(matching.eq([line]), "{saved:?}");
    // 实时的接收边界不影响磁盘历史；打开窗口之前的记录仍可查到。
    assert!(saved.iter().any(|row| row.contains("before_viewer")), "{saved:?}");
    // 历史通道只接受规范文件名，旧配置入口和附加筛选参数均无效。
    for (action, args) in [
        ("logFile", json!({"name":format!("../{name}")})),
        ("logFile", json!({"name":name,"offset":0})),
        ("livePage", json!({"after":0, "limit":10})),
        ("setConfig", json!({})),
    ] {
        let reply = writer.exchange(action, args)?;
        assert_eq!(reply["ok"], false, "{action}：{reply}");
    }
    Ok(())
}

#[test]
fn saving_log_storage_policy_does_not_require_the_recovery_store() -> TestResult {
    let home = tempfile::tempdir()?;
    let path = home.path();
    let initial = Command::new(APP)
        .env("HOME", path)
        .env("XDG_CONFIG_HOME", path.join("elsewhere"))
        .env_remove(ssmt4_linux::RESOURCE_ENV)
        .current_dir(path)
        .output()?;
    assert!(initial.status.success(), "{}", String::from_utf8_lossy(&initial.stderr));
    // 保留固定标记，只移开实际恢复库来模拟不可用。
    let root = path.join(".SSMT4-Linux");
    let moved = fs::rename(root.join("Metadata"), root.join("old-metadata"));
    moved?;
    let file = root.join("config/log-storage.json");
    let sidecar = file.with_added_extension("tmp");
    let retained = root.join("retained-policy");
    // 保留一个被旧暂存名引用的用户文件，不允许新策略通过它写出。
    let written = fs::write(&retained, b"unrelated policy sidecar");
    written?;
    symlink(&retained, &sidecar)?;
    let (child, mut control) = start_writer(path)?;
    let mut policy: Value = control.accepted("storagePolicy", json!({}))?;
    policy["enabled"] = json!(false);
    control.accepted::<Value>("setStoragePolicy", policy)?;
    drop(control);
    assert!(child.wait_with_output()?.status.success());
    // 回读实际业务文件，不能只相信日志进程返回的成功值。
    let live: Value = serde_json::from_slice(&fs::read(&file)?)?;
    assert_eq!(live["enabled"], false);
    assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::read_link(&sidecar)?, retained);
    let retained_bytes = fs::read(&sidecar)?;
    assert_eq!(retained_bytes, b"unrelated policy sidecar");
    assert!(!root.join("Metadata").exists());
    Ok(())
}

#[test]
fn storage_form_and_writer_share_limits_without_changing_legacy_policy() -> TestResult {
    let home = tempfile::tempdir()?;
    let (child, mut control) = start_writer(home.path())?;
    // 新旧入口应看到同一份配置，表单约束不应成为磁盘字段。
    let form: Value = control.accepted("storagePolicyForm", json!({}))?;
    let original: Value = control.accepted("storagePolicy", json!({}))?;
    assert_eq!(form["policy"], original);
    assert_eq!(form["minCompressedFileMiB"], 1);
    assert_eq!(control.exchange("storagePolicyForm", json!({"enabled":false}))?["code"], "INVALID");
    // 写者在接收配置而非界面预览时执行上限检查；拒绝不应改变已有配置。
    let mut boundary = original.clone();
    let limits = form["limits"].as_object().expect("form limits");
    assert_eq!(limits.len(), 6);
    for (key, limit) in limits {
        let mut excessive = original.clone();
        excessive[key] = (limit.as_u64().expect("numeric limit") + 1).into();
        assert_eq!(control.exchange("setStoragePolicy", excessive)?["code"], "INVALID");
        boundary[key] = limit.clone();
    }
    // 开启压缩时零大小会破坏分卷约束，即使其他字段全部合法也必须拒绝。
    boundary["compress"] = json!(true);
    assert_eq!(control.exchange("setStoragePolicy", with_file_limit(boundary.clone(), 0))?["code"], "INVALID");
    assert_eq!(control.accepted::<Value>("storagePolicy", json!({}))?, original);
    assert_eq!(control.accepted::<Value>("setStoragePolicy", boundary.clone())?, boundary);
    // 关闭压缩后同一个零值恢复为不限制单卷大小。
    boundary["compress"] = json!(false);
    boundary["maxFileMiB"] = json!(0);
    assert_eq!(control.accepted::<Value>("setStoragePolicy", boundary.clone())?, boundary);
    drop(control);
    assert!(child.wait_with_output()?.status.success());
    Ok(())
}

#[test]
fn saved_storage_policy_archives_and_can_disable_only_disk_output() -> TestResult {
    let home = tempfile::tempdir()?;
    let policy = save_custom_rollover(home.path())?;
    // 保存策略的进程写第一卷，再准备八卷，压缩发生于第十卷关闭时。
    for n in 0..8 {
        let run = complete(&mut command(home.path()), &[entry("ERROR", &format!("before-marker-{n}"))])?;
        assert!(run.status.success(), "{run:?}");
    }
    let message = "archived-marker";
    write_then_disable_disk(home.path(), policy, message)?;
    assert!(session_parts(home.path())?.is_empty(), "十卷应被已发布的 ZIP 替代");
    assert_disabled_writer(home.path(), message)?;
    Ok(())
}

fn write_then_disable_disk(home: &Path, mut policy: Value, message: &str) -> io::Result<()> {
    let (child, mut control) = start_writer(home)?;
    assert_eq!(control.accepted::<Value>("storagePolicy", json!({}))?, policy);
    control.submit(&[entry("ERROR", message)])?;
    // 待写内容仍按本次策略归档；关闭写入只能影响下次启动。
    policy["enabled"] = json!(false);
    control.accepted::<Value>("setStoragePolicy", policy)?;
    drop(control);
    assert!(child.wait_with_output()?.status.success());
    Ok(())
}

fn save_custom_rollover(home: &Path) -> io::Result<Value> {
    let (mut child, mut control) = start_writer(home)?;
    let policy: Value = control.accepted("storagePolicy", json!({}))?;
    // 诊断可先于普通启动，查询默认策略不得建立任何活动业务目录或布局索引。
    let root = home.join(".SSMT4-Linux");
    assert!(!root.join("config").exists());
    assert!(!root.join("locations/locations.json").exists());
    assert_eq!(policy["maxFileMiB"], 20);
    assert_eq!(policy["maxFiles"], 10);
    assert_eq!(policy["maxTotalMiB"], 512);
    assert_eq!(policy["compress"], true);
    assert_eq!(policy["rawGameCapture"], false);
    // 错误的配额或非布尔开关都不能覆盖已读取的策略。
    let mut invalid_capture = policy.clone();
    invalid_capture["rawGameCapture"] = json!("true");
    for invalid in [with_file_limit(policy.clone(), 0), invalid_capture] {
        assert_eq!(control.exchange("setStoragePolicy", invalid)?["code"], "INVALID");
    }
    let policy = control.accepted("setStoragePolicy", with_file_limit(policy, 1))?;
    drop(control);
    assert!(child.wait()?.success());
    Ok(policy)
}

fn with_file_limit(mut policy: Value, mib: u64) -> Value {
    policy["maxFileMiB"] = json!(mib);
    policy
}

// 使用真正的新进程，在磁盘关闭的同时验证历史和实时不被误停。
fn assert_disabled_writer(home: &Path, message: &str) -> io::Result<()> {
    let previous = fs::read_dir(home.join(".SSMT4-Linux/logs"))?.count();
    let (child, mut control) = start_writer(home)?;
    let after: u64 = control.accepted("liveStart", json!({}))?;
    control.submit(&[entry("WARNING", "only-live-and-terminal")])?;
    control.accepted::<()>("flush", json!({}))?;
    let page: Page = control.accepted("livePage", json!({"after":after}))?;
    assert!(page.events.iter().any(|line| line.contains("only-live-and-terminal")));
    let files: Vec<String> = control.accepted("logFiles", json!({}))?;
    assert_eq!(files.len(), 10, "历史应按原始文件名列出十份归档日志");
    let mut found = false;
    for name in files {
        let lines: Vec<String> = control.accepted("logFile", json!({"name":name}))?;
        found |= lines.iter().any(|line| line.contains(message));
    }
    assert!(found, "归档的历史缺少最后关闭的日志");
    drop(control);
    let output = child.wait_with_output()?;
    assert!(String::from_utf8_lossy(&output.stderr).contains("only-live-and-terminal"));
    assert_eq!(fs::read_dir(home.join(".SSMT4-Linux/logs"))?.count(), previous);
    Ok(())
}
