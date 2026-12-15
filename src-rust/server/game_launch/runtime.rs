//! 运行助手消费桌面保存的配置，并在同一进程生命周期内持有游戏与前缀租约。

use super::{
    capture::{Capture, Stage},
    options::{self, MigotoMode, Options},
    profile::RuntimeMode,
    session::Session,
};
use crate::server::migoto::Protocol;
use crate::server::{
    filesystem::{UserDirs, open_existing},
    game_install::{guard, imports, layout, prefix_launcher, registry, rules},
    migoto,
    resource_updater::game::InstallSource,
};
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

mod bridge;
mod config;
pub(super) use config::{checked_runtime, defaults, fill};
mod entry;
mod environment;
pub(super) use environment::reserved_variable;
pub(in crate::server) use environment::{
    installer as installer_policy, require_environment, validate_resources as validate_environment_resources,
};
mod execution;
mod graphics;
pub(super) mod mod_bridge;
mod monitor;
pub(in crate::server) use monitor::validate_log_resources;
mod plan;
mod query;
mod runner;
pub use runner::runtime_worker;
mod tools;
pub use query::runtime_query;
mod windows;
mod worker;

use mod_bridge::{is_publisher_route, target_task};

pub(super) fn protocol(runtime: &Value) -> io::Result<RuntimeMode> {
    Ok(environment::mode(runtime)?.protocol())
}

pub(in crate::server) fn for_game<T>(id: &str, execute: impl FnOnce(Option<&str>) -> io::Result<T>) -> io::Result<T> {
    let name = crate::server::resource_updater::game::runtime_environment(&UserDirs::current()?.data_dir(), id)?;
    let selected = name.as_deref();
    let scoped = || execute(selected);
    environment::scoped(selected, scoped)
}

// 复用启动时经过验证的游戏资源选择与运行档案，不读取草稿或运行进程。
pub(in crate::server) fn preview_install_environment(game: &str, flag: &str) -> io::Result<Value> {
    for_game(game, |_| {
        let database = crate::server::database::for_user()?;
        let connection = database.read_connection().map_err(io::Error::other)?;
        let profile = super::profile::load_for_launch(connection, game)?.unwrap_or(Value::Null);
        let runtime = config::checked_runtime(&profile)?;
        let vars = environment::preview::literal_rules(game, flag, &runtime)?;
        Ok(Value::Array(vars.into_iter().map(|(key, value)| json!({"key":key,"value":value})).collect()))
    })
}

pub(in crate::server) fn argument_tokens() -> io::Result<Vec<String>> {
    environment::tokens()
}

// 先用安装收据解析官方入口；关联的外部正文不是启动器的依赖或备用入口。
fn installed_target((db, id): (&Connection, &str), report_offline: bool) -> io::Result<Option<registry::Installed>> {
    // 外部更新占用登记时也必须拒绝导入回退，避免使用正在替换的正文。
    crate::server::game_install::check_external_update_idle(db, id)?;
    if let Some(record) = registry::lookup(db, id)? {
        if record.online()? {
            return Ok(Some(record));
        }
        if record.prefix_entry().is_some() {
            return Err(io::Error::other("受管安装不可用，请检查游戏目录和 Wine Prefix。"));
        }
        if report_offline {
            return Err(io::Error::other("受管游戏离线，或登记的安装收据与主程序已缺失或改变。"));
        }
    }
    Ok(None)
}

fn target(game: (&Connection, &str), profile: &Value, with_rules: bool) -> io::Result<Option<Value>> {
    let mode = RuntimeMode::from_profile(profile);
    resolve_target(game, if with_rules { TargetPurpose::Launch(mode) } else { TargetPurpose::Paths(mode) })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetPurpose {
    Paths(RuntimeMode),
    Launch(RuntimeMode),
    Check,
    Publisher,
}

fn resolve_target(game: (&Connection, &str), purpose: TargetPurpose) -> io::Result<Option<Value>> {
    let (db, id) = game;
    if let Some(record) = installed_target(game, matches!(purpose, TargetPurpose::Check | TargetPurpose::Publisher))? {
        return worker_target((db, &record), purpose).map(Some);
    }
    // 预览沿用草稿，实际会话沿用刚加载的配置；部署和发行商操作仍是 Windows 协议。
    let mode = match purpose {
        TargetPurpose::Paths(mode) | TargetPurpose::Launch(mode) => mode,
        TargetPurpose::Check | TargetPurpose::Publisher => RuntimeMode::Proton,
    };
    imports::lookup(db, id)?
        .map(|binding| {
            let mut target = binding.launch_target(mode)?;
            target["channel"] = json!(binding.channel);
            Ok(target)
        })
        .transpose()
}

// 部署已持数据库写事务，只借当前登记和收据，不重开资源库争迁移写锁。
pub(crate) fn migoto_deployment_task(game: (&Connection, &str), mode: MigotoMode) -> io::Result<Option<String>> {
    if mode.protocol() != Protocol::Importer {
        let Some(target) = resolve_target(game, TargetPurpose::Check)? else { return Ok(None) };
        if is_publisher_route(&target) {
            return Err(io::Error::other("当前发行方启动链没有已验证的 DX12 本体参数传递方式。"));
        }
        return Ok(target_task(&target).map(str::to_owned));
    }
    dx11_deployment_task(game)
}

fn dx11_deployment_task(game: (&Connection, &str)) -> io::Result<Option<String>> {
    // DX11 的发行方启动仍要求受管任务关联同一份已核验的正文。
    if let Some(record) = installed_target(game, false)? {
        if record.prefix_entry().is_some() {
            publisher_body(game, record.job_id)?;
        }
        return Ok(Some(record.job_id.to_string()));
    }
    let Some(binding) = imports::lookup(game.0, game.1)? else { return Ok(None) };
    binding.check_independent(RuntimeMode::Proton)?;
    Ok(Some(binding.job_id.to_string()))
}

// C: 入口仍运行原启动器；只在启用 3DMigoto 或部署时核验同任务的外部正文。
fn publisher_body((db, id): (&Connection, &str), job: i64) -> io::Result<PathBuf> {
    let body = imports::lookup(db, id)?.ok_or_else(|| io::Error::other("请先为当前受管启动器关联游戏正文。"))?;
    body.publisher_body(job)
}

fn launch_source((db, id): (&Connection, &str)) -> io::Result<Option<InstallSource>> {
    // 启动只核对这款游戏的交付单与登记，不在执行前尝试发布其他游戏的恢复凭据。
    let source = InstallSource::for_check(db, id);
    // 只回退真正缺失的来源，摘要或声明损坏不能绕开启动策略。
    match source {
        Ok(source) => Ok(Some(source)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 保存相对路径只核对登记和启动策略，允许游戏盘暂时离线，不将当前目录当作游戏根。
pub(super) fn require_direct_game((db, id): (&Connection, &str)) -> io::Result<()> {
    let direct = match registry::lookup(db, id)? {
        Some(row) if row.prefix_entry().is_some() => false,
        Some(row) => prefix_launcher::select_for_launch((db, &row), launch_source((db, id))?.as_ref(), false)?.is_none(),
        None => imports::lookup(db, id)?.is_some_and(|body| !body.associated() && body.launcher.is_none()),
    };
    if direct {
        Ok(())
    } else {
        Err(io::Error::other("仅已安装或导入的直启游戏支持相对主程序路径，请使用绝对路径。"))
    }
}

// 共用安装投影和来源验证，唯有预检不更新发行方入口缓存。
fn worker_target((db, record): (&Connection, &registry::Installed), purpose: TargetPurpose) -> io::Result<Value> {
    let paths = layout::paths(record.job_id, &record.folder)?;
    let source = launch_source((db, &record.game_id))?;
    let update = matches!(purpose, TargetPurpose::Launch(_) | TargetPurpose::Paths(_));
    let prefix_launcher = prefix_launcher::select_for_launch((db, record), source.as_ref(), update)?;
    // 提取配置后立即释放资源目录租约，不把它带入风控的安装文件读取。
    let release_rules = source.map(|source| source.rules);
    // 路径查询只投影入口，不在扫描时触发实际启动的规则检查。
    let (launcher, steam_deck) = if matches!(purpose, TargetPurpose::Paths(_) | TargetPurpose::Publisher) {
        (None, false)
    } else {
        rules::launch(record, release_rules)?
    };
    let mut target = json!({"taskId": record.job_id.to_string(), "gameDir": paths.game, "prefix": paths.prefix,
        "entry": record.entry, "entryInPrefix": record.prefix_entry().is_some(),
        "version": record.version, "channel": record.channel, "launcher": launcher, "prefixLauncher": prefix_launcher});
    // 默认不传标志，避免普通启动改变原有环境。
    if steam_deck {
        target[rules::LAUNCH_ENVIRONMENT_FLAG] = Value::Bool(true);
    }
    Ok(target)
}

fn reserve_prefix(profile: &Value, custom: &Path, target: Option<&Value>) -> io::Result<Option<(PathBuf, File)>> {
    // 原生游戏不锁前缀；C: 中的安装必须锁住登记的容器而不是自定义容器。
    if RuntimeMode::from_profile(profile) == RuntimeMode::Native {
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

// 预览与真实启动都从活动清单取得参数。Mod 会话沿用已冻结的快照，发行方入口不接收游戏参数。
fn game_input(game: &str, launch: &options::Launch, mut input: Value) -> io::Result<Value> {
    // 游戏身份由宿主持有，关掉 Mod 后游戏限定的环境规则仍然生效。
    input["gameId"] = json!(game);
    let direct = input["migoto"].is_null()
        && RuntimeMode::from_profile(&input["profile"]) == RuntimeMode::Proton
        && !is_publisher_route(&input["target"]);
    if direct && launch.force_renderer {
        input["rendererArgument"] = Value::String(migoto::renderer_argument(game, launch.migoto_mode)?);
    }
    Ok(input)
}

fn options(profile: &Value) -> io::Result<Options> {
    let options = if profile.is_null() { Options::new(&json!({}))? } else { Options::new(profile)? };
    options.launch.validate()?;
    Ok(options)
}

// 界面路径查询只返回选中的程序与工作目录，内部路由字段留在宿主。
fn public_paths(files: entry::Files) -> Value {
    json!({"executable":files.executable,"cwd":files.cwd})
}

pub(super) fn inspect(game: (&Connection, &str), profile: Value, action: &str) -> io::Result<Value> {
    // 路径查询不检查玩家是否已应用风控前置，但必须与启动选择同一渠道入口。
    let launch = options(&profile)?.launch;
    let preview = action == "preview";
    let target = target(game, &profile, preview)?;
    if !preview {
        config::normalize(&profile, &launch)?;
        let files = entry::resolve(target.as_ref().unwrap_or(&Value::Null), &launch, (RuntimeMode::from_profile(&profile), None))?;
        return Ok(public_paths(files));
    }
    let migoto = mod_bridge::input(game, (&profile, &launch), target.as_ref())?.map(|(input, _)| input);
    let input = game_input(game.1, &launch, worker_input(profile, target, migoto))?;
    // 手动安装的插件可能继承宿主设置。预览只读这个字段，不将完整进程环境交给界面。
    let key = &environment::bridge()?.addon;
    let inherited = std::env::var(key).ok().map(|v| (key.clone(), v)).into_iter().collect();
    plan::preview(&plan::build(&input, inherited, false)?)
}

fn load_profile((db, id): (&Connection, &str), capture: &Capture<'_>) -> io::Result<(File, Value)> {
    // 先拿租约再读取配置，禁用清理完成后不可能继续使用旧开关。
    let lease = guard::game(id).inspect_err(|_| capture.opened(None))?;
    let loaded = super::profile::load_for_launch(db, id);
    let title = loaded.as_ref().ok().and_then(Option::as_ref).and_then(|profile| profile["info"]["name"].as_str());
    capture.opened(title);
    Ok((lease, loaded?.unwrap_or(Value::Null)))
}

struct PreparedLaunch {
    lease: File,
    input: Value,
    prefix: Option<(PathBuf, File)>,
}

// 只复用已声明的入口、会话租约和注册的 Proton；不运行玩家的脚本、包装器或 Mod。
fn publisher_target(game: (&Connection, &str), job: &str, profile: &Value) -> io::Result<(Value, Value)> {
    let mut target = resolve_target(game, TargetPurpose::Publisher)?
        .filter(|target| target_task(target) == Some(job) && (target["entryInPrefix"] == true || target["prefixLauncher"].is_object()))
        .ok_or_else(|| io::Error::other("这个安装没有可核实的官方启动器入口。"))?;
    target["publisherExact"] = Value::Bool(true);
    let original = &profile["runtime"];
    let mode = original["mode"]
        .as_str()
        .filter(|_| RuntimeMode::from_profile(profile) == RuntimeMode::Proton)
        .unwrap_or(environment::default_windows_mode()?);
    let selected = environment::mode(&json!({"mode":mode}))?.component()?;
    let version = original["proton"]["version"]
        .as_str()
        .filter(|version| !selected.legacy_choices().get(*version).is_some_and(|choice| choice.directory == Some(true)))
        .unwrap_or("default");
    Ok((target, json!({"runtime": {"mode": mode, "proton": {"version": version}}})))
}

impl PreparedLaunch {
    fn new(game: (&Connection, &str), publisher_job: Option<&str>, capture: &Capture<'_>) -> io::Result<Self> {
        let (lease, profile) = load_profile(game, capture)?;
        if let Some(job) = publisher_job {
            let (target, profile) = publisher_target(game, job, &profile)?;
            let prefix = reserve_prefix(&profile, Path::new(""), Some(&target))?;
            return Ok(Self { lease, prefix, input: worker_input(profile, Some(target), None) });
        }
        let options = options(&profile)?;
        let target = target(game, &profile, true)?;
        // 持有游戏租约后冻结配置，写入任何旧部署副本之前先锁定 Prefix。
        let (migoto, workspace) = mod_bridge::input(game, (&profile, &options.launch), target.as_ref())?.unzip();
        let prefix = reserve_prefix(&profile, &options.launch.prefix, target.as_ref())?;
        if let Some(deployment) = migoto.as_ref() {
            if let Some(reason) = deployment["deploymentError"].as_str() {
                return Err(io::Error::other(reason));
            }
            // 预览可展示缺少部署的配置，真正启动不能自动创建部署。
            if options.launch.migoto_mode.protocol() == Protocol::Importer
                && let Some(task) = target_task(deployment)
            {
                migoto::dx11::prepare(
                    &UserDirs::current()?.data_dir(),
                    (task, deployment["importer"].as_str().unwrap_or_default(), options.launch.migoto_mode),
                )?;
            }
        }
        if let Some(task) = workspace {
            migoto::local_mods::prepare_workspace(&task, options.launch.migoto_mode)?;
        }
        let input = game_input(game.1, &options.launch, worker_input(profile, target, migoto))?;
        Ok(Self { lease, prefix, input })
    }
}

fn launch(
    game: (&Connection, &str),
    (environment, publisher_job): (Option<&str>, Option<&str>),
    capture: &mut Capture<'_>,
) -> io::Result<Value> {
    // 保留租约直至游戏执行器退出，避免游戏或前缀在脚本执行期间被卸载、重建。
    let PreparedLaunch { lease, mut input, prefix } =
        PreparedLaunch::new(game, publisher_job, capture).inspect_err(|error| capture.failed(Stage::Preparation, error))?;
    let session = Session::begin(std::iter::once(&lease).chain(prefix.iter().map(|(_, lock)| lock)))
        .inspect_err(|error| capture.failed(Stage::Preparation, error))?;
    input["environmentModule"] = json!(environment);
    run_session(input, prefix.as_ref().map(|(path, _)| path.as_path()), (&session, capture))
}

// 暂存失败和图形层复核失败均归到图形准备阶段。任一步失败都会释放独占副本。
fn session_graphics(input: &mut Value) -> io::Result<Option<tempfile::TempDir>> {
    let owner = graphics::prepare(&mut input["plan"])?;
    bridge::verify_launch(input)?;
    Ok(owner)
}

fn run_session(mut input: Value, prefix: Option<&Path>, (session, capture): (&Session, &mut Capture<'_>)) -> io::Result<Value> {
    // 只有真实会话传递已锁前缀和诊断令牌。
    input["lockedPrefix"] = json!(prefix);
    // 启动快照由持有租约的宿主生成。只交付可表示的环境，私有通道由环境合成器排除。
    let inherited = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect();
    input["plan"] = plan::build(&input, inherited, true).inspect_err(|error| capture.failed(Stage::Preparation, error))?;
    // 宿主持有副本直到工作器和后置脚本退出。临时路径不得用于预览或写回玩家配置。
    let _graphics = session_graphics(&mut input).inspect_err(|error| capture.failed(Stage::Graphics, error))?;
    input["diagnostics"] = capture.settings(session.token());
    // DX11 文件只在真实进程通过前置脚本后发布。传递就绪信号时不得携带路径或修改指令。
    let result = bridge::run(&input, || session.stopped(), || worker::run(&input, session, capture));
    if !session.stopped() {
        capture.check_completion();
    }
    result
}

pub(super) fn operate(
    game: (&Connection, &str),
    (environment, publisher_job): (Option<&str>, Option<&str>),
    out: impl Write,
) -> io::Result<()> {
    let mut capture = Capture::begin(game.1);
    let mut reply = None;
    // 阶段失败与真实顶层结果分别交付；告警不会改变它们的成功、失败或退出状态。
    let result = environment::scoped(environment, || launch(game, (environment, publisher_job), &mut capture)).map(|value| {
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
