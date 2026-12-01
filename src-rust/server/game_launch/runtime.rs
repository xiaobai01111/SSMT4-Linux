//! 运行助手消费桌面保存的配置，并在同一进程生命周期内持有游戏与前缀租约。

use super::{
    capture::{Capture, FD_ENV, Stage, framed_lines},
    options::Options,
    session::Session,
};
use crate::server::{
    filesystem::{UserDirs, open_existing},
    game_install::{guard, imports, layout, prefix_launcher, registry, rules},
    migoto,
    resource_updater::game::InstallSource,
};
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

// 先用安装收据解析官方入口；关联的外部正文不是启动器的依赖或备用入口。
fn installed_target((db, id): (&Connection, &str)) -> io::Result<Option<registry::Installed>> {
    crate::server::game_install::check_external_update_idle(db, id)?;
    if let Some(record) = registry::lookup(db, id)? {
        if record.online()? {
            return Ok(Some(record));
        }
        if record.prefix_entry().is_some() {
            return Err(io::Error::other("受管安装不可用，请检查游戏目录和 Wine Prefix。"));
        }
    }
    Ok(None)
}

pub(crate) fn target(game: (&Connection, &str), with_rules: bool) -> io::Result<Option<Value>> {
    let (db, id) = game;
    if let Some(record) = installed_target(game)? {
        return worker_target((db, &record), with_rules).map(Some);
    }
    // 不因断盘或入口变化绕过登记，只有未登记时才可手动启动。
    imports::lookup(db, id)?.map(|binding| binding.launch_target()).transpose()
}

// 部署已持数据库写事务，只借当前登记和收据，不重开资源库争迁移写锁。
pub(crate) fn migoto_deployment_task(game: (&Connection, &str)) -> io::Result<Option<String>> {
    if let Some(record) = installed_target(game)? {
        if record.prefix_entry().is_some() {
            publisher_body(game, record.job_id)?;
        }
        return Ok(Some(record.job_id.to_string()));
    }
    let Some(binding) = imports::lookup(game.0, game.1)? else { return Ok(None) };
    binding.check_independent()?;
    Ok(Some(binding.job_id.to_string()))
}

// C: 入口仍运行原启动器；只在启用 3DMigoto 或部署时核验同任务的外部正文。
fn publisher_body((db, id): (&Connection, &str), job: i64) -> io::Result<PathBuf> {
    let body = imports::lookup(db, id)?.ok_or_else(|| io::Error::other("请先为当前受管启动器关联游戏正文。"))?;
    body.publisher_body(job)
}

// 路径查询和实际启动共享同一投影；只有风控前置需要区分模式。
fn worker_target((db, record): (&Connection, &registry::Installed), with_rules: bool) -> io::Result<Value> {
    let paths = layout::paths(record.job_id, &record.folder)?;
    // 只回退真正缺失的来源，摘要或声明损坏不能绕开启动策略。
    let source = match InstallSource::for_game(&record.game_id) {
        Ok(source) => Some(source),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let prefix_launcher = prefix_launcher::select(db, record, source.as_ref())?;
    // 提取配置后立即释放资源目录租约，不把它带入风控的安装文件读取。
    let release_rules = source.map(|source| source.rules);
    let (launcher, steam_deck) = if with_rules { rules::launch(record, release_rules)? } else { (None, false) };
    let mut target = json!({"taskId": record.job_id.to_string(), "gameDir": paths.game, "prefix": paths.prefix,
        "entry": record.entry, "entryInPrefix": record.prefix_entry().is_some(),
        "version": record.version, "launcher": launcher, "prefixLauncher": prefix_launcher});
    // 默认不传标志，避免普通启动改变原有环境。
    if steam_deck {
        target["steamDeck"] = Value::Bool(true);
    }
    Ok(target)
}

fn reserve_prefix(profile: &Value, custom: &Path, target: Option<&Value>) -> io::Result<Option<(PathBuf, File)>> {
    // 原生游戏不锁前缀；C: 中的安装必须锁住登记的容器而不是自定义容器。
    if profile["runtime"]["mode"] == "native" {
        return Ok(None);
    }
    let managed = target.and_then(|t| t["prefix"].as_str()).map(Path::new);
    // C: 固定使用安装前缀；导入工作区的默认 Prefix 同样不能解析为目录别名。
    let fixed = target.filter(|t| t["entryInPrefix"] == true || (t["imported"] == true && custom.as_os_str().is_empty())).and(managed);
    let path = fixed.map_or_else(|| canonical_prefix(custom, managed), |path| Ok(path.to_path_buf()))?;
    let dir = open_existing(&path)?;
    guard::exclusive(&dir)?;
    Ok(Some((path, dir)))
}

fn canonical_prefix(custom: &Path, managed: Option<&Path>) -> io::Result<PathBuf> {
    let path = if custom.as_os_str().is_empty() {
        managed.ok_or_else(|| io::Error::other("请安装游戏或设置自定义 Wine Prefix。"))?
    } else {
        custom
    };
    // 允许自定义目录别名；锁住解析后的目标，不能让别名随后改变执行路径。
    path.canonicalize().map_err(|error| io::Error::new(error.kind(), "游戏的 Wine Prefix 不可用。"))
}

fn marked_message(line: &[u8]) -> Option<&str> {
    let message = std::str::from_utf8(line.strip_prefix(b"SSMT4_GAME_FAILURE: ")?).ok()?;
    (!message.is_empty()).then_some(message)
}

fn marked_error(input: impl Read) -> io::Result<String> {
    let mut detail = String::new();
    let mut separators = ["", "；"].into_iter();
    // Node 自己的警告不属于业务诊断，可能含路径；只取助手明确标注的有界行。
    framed_lines(input, 4096, |line| {
        let Some(message) = marked_message(line) else {
            return;
        };
        // 游戏和后置脚本都失败时保留两者；不能让最后一个阶段覆盖已有的退出证据。
        let Some(separator) = separators.next() else {
            return;
        };
        detail.push_str(separator);
        detail.extend(message.chars().take(512));
    })?;
    Ok(detail)
}

fn worker_reply(stream: impl Read, capture: Option<&mut Capture<'_>>) -> io::Result<Value> {
    match capture {
        Some(capture) => Ok(capture_reply(stream, capture)),
        None => bounded_reply(stream),
    }
}

fn capture_reply(stream: impl Read, capture: &mut Capture<'_>) -> Value {
    // 管道失败不改变业务退出码，未交付的终态仍由会话租约区分。
    if capture.drain(stream).is_err() {
        capture.collector_incomplete();
    }
    json!({"completed": true})
}

fn bounded_reply(mut stream: impl Read) -> io::Result<Value> {
    // 预览可包含长参数。过长的 JSON 拒绝整份回执，余下字节继续排空。
    const LIMIT: usize = 16 * 1024 * 1024;
    let mut bytes = Vec::new();
    stream.by_ref().take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        io::copy(&mut stream, &mut io::sink())?;
        return Err(io::Error::other("启动回执超过限制。"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn node_command(action: &str) -> io::Result<Command> {
    // 解释器由桌面宿主选择；不执行渲染器提供的程序或脚本文本。
    let node = env::var_os("SSMT4_RUNTIME_NODE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("请在桌面应用中使用游戏启动功能。"))?;
    let script = env::current_dir()?.join("electron/library/game-runtime/worker.mjs");
    let mut command = Command::new(node);
    // Node 只取得三个标准流；fd 3 标记也不能传给游戏或脚本。
    command
        .arg(script)
        .arg(action)
        .env_remove(FD_ENV)
        .env("ELECTRON_RUN_AS_NODE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(command)
}

fn preparation(error: io::Error) -> (Stage, io::Error) {
    (Stage::Preparation, error)
}

fn start_worker(action: &str, input: &Value, session: Option<&Session>) -> Result<(Child, Vec<u8>), (Stage, io::Error)> {
    let mut command = node_command(action).map_err(preparation)?;
    if let Some(session) = session {
        session.worker(&mut command);
    }
    // 在启动解释器之前编码快照，任何失败都不会留下孤立的执行器。
    let request = serde_json::to_vec(input).map_err(io::Error::from).map_err(preparation)?;
    command.spawn().map(|child| (child, request)).map_err(|error| (Stage::Spawn, error))
}

fn worker(action: &str, input: &Value, managed: Option<(&Session, &mut Capture<'_>)>) -> io::Result<Value> {
    let (session, mut capture) = managed.unzip();
    let (child, request) = start_worker(action, input, session).map_err(|(stage, error)| {
        if let Some(capture) = &mut capture {
            capture.failed(stage, &error);
        }
        error
    })?;
    supervise_worker(child, &request, capture)
}

fn supervise_worker(mut child: Child, request: &[u8], capture: Option<&mut Capture<'_>>) -> io::Result<Value> {
    // 私有 JSON 不出现在 argv；写完即关闭管道，Node 才能开始处理。
    let sent = child.stdin.take().expect("已配置执行器输入管道").write_all(request);
    // 执行器协议与业务回执分流。读取 stdout 与 wait/drain stderr 并发，内存不随游戏输出增加。
    let stream = child.stdout.take().expect("已配置执行器回执管道");
    let errors = child.stderr.take().expect("已配置执行器错误管道");
    let (value, status, detail) = std::thread::scope(|scope| -> io::Result<_> {
        let errors = scope.spawn(|| marked_error(errors));
        let value = worker_reply(stream, capture);
        let status = child.wait()?;
        Ok((value, status, errors.join().ok().and_then(Result::ok)))
    })?;
    if !status.success() {
        // 执行器状态只在没有明确业务原因时才是主要诊断。
        let reason = detail.filter(|message| !message.is_empty());
        return Err(io::Error::other(reason.unwrap_or_else(|| format!("游戏执行器退出（{status}）。"))));
    }
    let reply = value?;
    sent?;
    Ok(reply)
}

fn worker_input(profile: Value, target: Option<Value>, migoto: Option<Value>) -> Value {
    // 快照可能带大块图像，移动既有 JSON 而不是把整个配置再深拷贝一份。
    let mut input = Map::from_iter([
        ("profile".into(), profile),
        ("target".into(), target.unwrap_or(Value::Null)),
        ("lockedPrefix".into(), Value::Null),
        ("diagnostics".into(), Value::Null),
    ]);
    if let Some(migoto) = migoto {
        input.insert("migoto".into(), migoto);
    }
    Value::Object(input)
}

// 先看游戏开关和运行模式，再读取全局开关；关闭时不要求资源清单、包或安装任务。
fn migoto_input((db, id): (&Connection, &str), (profile, enabled): (&Value, bool), target: Option<&Value>) -> io::Result<Option<Value>> {
    if !enabled || profile["runtime"]["mode"] == "native" {
        return Ok(None);
    }
    let Some((importer, options)) = migoto::for_game((db, id))? else {
        return Ok(None);
    };
    let missing = || io::Error::other("3DMigoto 需要可用的受管安装或外部游戏登记。");
    let target = target.ok_or_else(missing)?;
    let task = target["taskId"].as_str().ok_or_else(missing)?;
    let data = UserDirs::current()?.data_dir();
    let mut input = json!({"dataDir": data, "taskId": task, "importer": importer.id, "options": options});
    if target["entryInPrefix"] == true {
        let job = task.parse().map_err(io::Error::other)?;
        input["publisherBody"] = json!(publisher_body((db, id), job)?);
    }
    Ok(Some(input))
}

fn options(profile: &Value) -> io::Result<Options> {
    let options = if profile.is_null() { Options::default() } else { Options::new(profile)? };
    options.launch.validate()?;
    Ok(options)
}

pub(super) fn validate_launch(launch: &Value) -> io::Result<()> {
    // 只发送启动分组，不复制配置里的媒体或准备游戏进程。
    match worker("validate", launch, None)? {
        Value::Null => Ok(()),
        Value::String(message) => Err(io::Error::new(io::ErrorKind::InvalidInput, message)),
        _ => Err(io::Error::other("启动配置字段类型或选项无效。")),
    }
}

pub(crate) fn deploy_migoto(input: &Value) -> io::Result<()> {
    worker("deploy-migoto", input, None).map(drop)
}

pub(super) fn inspect(game: (&Connection, &str), profile: Value, action: &str) -> io::Result<Value> {
    // 路径查询不检查玩家是否已应用风控前置，但必须与启动选择同一渠道入口。
    let launch = options(&profile)?.launch;
    let preview = action == "preview";
    let target = target(game, preview)?;
    let migoto = if preview { migoto_input(game, (&profile, launch.migoto_enabled), target.as_ref())? } else { None };
    worker(action, &worker_input(profile, target, migoto), None)
}

fn load_profile(id: &str, load: impl FnOnce() -> io::Result<Option<Value>>, capture: &Capture<'_>) -> io::Result<(File, Value)> {
    // 先拿租约再读取配置，禁用清理完成后不可能继续使用旧开关。
    let lease = guard::game(id).inspect_err(|_| capture.opened(None))?;
    let loaded = load();
    let title = loaded.as_ref().ok().and_then(Option::as_ref).and_then(|profile| profile["info"]["name"].as_str());
    capture.opened(title);
    Ok((lease, loaded?.unwrap_or(Value::Null)))
}

struct PreparedLaunch {
    lease: File,
    profile: Value,
    target: Option<Value>,
    prefix: Option<(PathBuf, File)>,
    migoto: Option<Value>,
}

impl PreparedLaunch {
    fn new(game: (&Connection, &str), load: impl FnOnce() -> io::Result<Option<Value>>, capture: &mut Capture<'_>) -> io::Result<Self> {
        let (lease, profile) = load_profile(game.1, load, capture)?;
        let options = options(&profile)?;
        let target = target(game, true)?;
        // 在游戏及 Prefix 租约保护下冻结资源映射和导入器配置，写盘留给执行器。
        let migoto = migoto_input(game, (&profile, options.launch.migoto_enabled), target.as_ref())?;
        let prefix = reserve_prefix(&profile, &options.launch.prefix, target.as_ref())?;
        migoto::local_mods::prepare_launch(migoto.as_ref()).map(|()| Self { lease, profile, prefix, target, migoto })
    }
}

fn launch(game: (&Connection, &str), load: impl FnOnce() -> io::Result<Option<Value>>, capture: &mut Capture<'_>) -> io::Result<Value> {
    // 保留租约直至 Node 完成，避免游戏或前缀在脚本执行期间被卸载、重建。
    let PreparedLaunch { lease, profile, target, prefix, migoto } =
        PreparedLaunch::new(game, load, capture).inspect_err(|error| capture.failed(Stage::Preparation, error))?;
    let session = Session::begin(std::iter::once(&lease).chain(prefix.iter().map(|(_, lock)| lock)))
        .inspect_err(|error| capture.failed(Stage::Preparation, error))?;
    let mut input = worker_input(profile, target, migoto);
    input["lockedPrefix"] = json!(prefix.as_ref().map(|(path, _)| path));
    input["diagnostics"] = capture.settings(session.token());
    let result = worker("launch", &input, Some((&session, capture)));
    if !session.stopped() {
        capture.check_completion();
    }
    result
}

pub(super) fn operate(game: (&Connection, &str), load: impl FnOnce() -> io::Result<Option<Value>>, out: impl Write) -> io::Result<()> {
    let mut capture = Capture::begin(game.1);
    let mut reply = None;
    // 阶段失败与真实顶层结果分别交付；告警不会改变它们的成功、失败或退出状态。
    let result = launch(game, load, &mut capture).map(|value| {
        reply = Some(value);
    });
    let warnings = capture.finish();
    if !warnings.is_empty() {
        reply.get_or_insert_with(|| json!({}))["captureWarnings"] = json!(warnings);
    }
    // 失败回执和告警走不同的流；即使告警写入失败，仍保留业务诊断和非零退出。
    let written = reply.map_or(Ok(()), |value| serde_json::to_writer(out, &value));
    result.and(written.map_err(io::Error::from))
}
