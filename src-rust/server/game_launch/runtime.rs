//! 运行助手消费桌面保存的配置，并在同一进程生命周期内持有游戏与前缀租约。

use super::{
    capture::{Capture, Stage},
    options::{Launch, MigotoMode, Options},
    session::Session,
};
use crate::server::{
    filesystem::{UserDirs, open_existing},
    game_install::{guard, imports, layout, prefix_launcher, registry, rules},
    migoto,
    resource_updater::game::InstallSource,
    system::System,
};
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

mod worker;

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

pub(crate) fn target(game: (&Connection, &str), with_rules: bool) -> io::Result<Option<Value>> {
    resolve_target(game, if with_rules { TargetPurpose::Launch } else { TargetPurpose::Paths })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetPurpose {
    Paths,
    Launch,
    Check,
}

fn resolve_target(game: (&Connection, &str), purpose: TargetPurpose) -> io::Result<Option<Value>> {
    let (db, id) = game;
    if let Some(record) = installed_target(game, purpose == TargetPurpose::Check)? {
        return worker_target((db, &record), purpose).map(Some);
    }
    // 不因断盘或入口变化绕过登记，只有未登记时才可手动启动。
    imports::lookup(db, id)?.map(|binding| binding.launch_target()).transpose()
}

// 部署已持数据库写事务，只借当前登记和收据，不重开资源库争迁移写锁。
pub(crate) fn migoto_deployment_task(game: (&Connection, &str), mode: MigotoMode) -> io::Result<Option<String>> {
    if mode != MigotoMode::Dx11 {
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
    binding.check_independent()?;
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

// 共用安装投影和来源验证，唯有预检不更新发行方入口缓存。
fn worker_target((db, record): (&Connection, &registry::Installed), purpose: TargetPurpose) -> io::Result<Value> {
    let paths = layout::paths(record.job_id, &record.folder)?;
    let source = launch_source((db, &record.game_id))?;
    let prefix_launcher = prefix_launcher::select_for_launch((db, record), source.as_ref(), purpose != TargetPurpose::Check)?;
    // 提取配置后立即释放资源目录租约，不把它带入风控的安装文件读取。
    let release_rules = source.map(|source| source.rules);
    // 路径查询只投影入口，不在扫描时触发实际启动的规则检查。
    let (launcher, steam_deck) = if purpose == TargetPurpose::Paths { (None, false) } else { rules::launch(record, release_rules)? };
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

// 关闭任一开关都不要求资源。两者开启时，原生模式不能绕过 Windows Bridge。
fn migoto_input(
    game: (&Connection, &str),
    (profile, launch): (&Value, &Launch),
    target: Option<&Value>,
) -> io::Result<Option<(Value, File)>> {
    if !launch.migoto_enabled {
        return Ok(None);
    }
    let Some(configured) = migoto::for_game(game)? else {
        return Ok(None);
    };
    if profile["runtime"]["mode"] == "native" {
        return Err(io::Error::other("3DMigoto 需要 Proton；请切回 Proton 或关闭模组后再启动。"));
    }
    let missing = || io::Error::other("3DMigoto 需要可用的受管安装或外部游戏登记。");
    let target = target.ok_or_else(missing)?;
    // 工作区按登记任务编号定位，而不从可能随路径变化的展示信息推导。
    let task = target_task(target).ok_or_else(missing)?;
    let workspace = migoto::local_mods::mode_workspace(game.0, (game.1, task), launch.migoto_mode)?;
    let publisher = migoto_publisher_body(game, launch.migoto_mode, Some(target))?;
    let data = UserDirs::current()?.data_dir();
    let mut input = migoto_snapshot((&data, Some(task)), Some(configured), launch.migoto_mode);
    add_publisher_body(&mut input, publisher);
    Ok(Some((input, workspace)))
}

fn add_publisher_body(input: &mut Value, publisher: Option<PathBuf>) {
    // 发行方仍由登记入口启动，Bridge 只接收同一任务已核验的游戏正文。
    if let Some(body) = publisher {
        input["publisherBody"] = json!(body);
    }
}

fn migoto_snapshot(
    (data, task): (&Path, Option<&str>),
    configured: Option<(migoto::Importer, migoto::Options)>,
    mode: MigotoMode,
) -> Value {
    let mut input = json!({"dataDir": data, "taskId": task});
    // 只对所选 DX12 路径探测；普通启动和 DX11 依赖不变。
    if mode != MigotoMode::Dx11 {
        input["vulkan64"] = json!(System::vulkan64_status());
        let deployed = configured
            .as_ref()
            .zip(task)
            .ok_or_else(|| io::Error::other("缺少已登记的游戏部署任务。"))
            .and_then(|((importer, options), task)| migoto::deployed_dx12((data, task), mode, (importer, options)));
        match deployed {
            Ok(fields) => input.as_object_mut().expect("启动快照为对象").extend(fields),
            Err(error) => input["deploymentError"] = json!(error.to_string()),
        }
    }
    add_importer_fields(&mut input, configured);
    input
}

fn add_importer_fields(input: &mut Value, configured: Option<(migoto::Importer, migoto::Options)>) {
    // 两份固定资源声明仍交给工作器，即使这次不从 DX12 部署读取文件。
    let Some((importer, options)) = configured else { return };
    input["importer"] = json!(importer.id);
    input["options"] = json!(options);
    if let Some(original) = importer.wwmi_dx12 {
        input["wwmiDx12"] = json!(original);
    }
    if let Some(dx12) = importer.dx12 {
        input["dx12"] = json!(dx12);
    }
}

fn migoto_publisher_body(game: (&Connection, &str), mode: MigotoMode, target: Option<&Value>) -> io::Result<Option<PathBuf>> {
    let Some(target) = target else {
        return Ok(None);
    };
    match mode {
        MigotoMode::Dx11 if target["entryInPrefix"] == true => {
            let invalid_task = || io::Error::other("无效的游戏任务编号。");
            let job = target_task(target).ok_or_else(invalid_task)?.parse().map_err(|_| invalid_task())?;
            publisher_body(game, job).map(Some)
        }
        // 专用 DX12 模式只支持已登记的直接入口，不绕过发行方启动链。
        MigotoMode::Zzmidx12 | MigotoMode::WwmiDx12 if is_publisher_route(target) => {
            Err(io::Error::other("当前发行方启动链没有已验证的 DX12 本体参数传递方式。"))
        }
        _ => Ok(None),
    }
}

fn is_publisher_route(target: &Value) -> bool {
    target["entryInPrefix"] == true || !target["prefixLauncher"].is_null() || !target["launcher"].is_null()
}

fn target_task(target: &Value) -> Option<&str> {
    // 任务号是十进制文本，不将它从可能被 JavaScript 舍入的数字反推。
    target["taskId"].as_str()
}

pub(super) fn migoto_check(game: (&Connection, &str), profile: Value) -> io::Result<Value> {
    let mode = options(&profile)?.launch.migoto_mode;
    let data = UserDirs::current()?.data_dir();
    // 草稿只选运行模式；DLL 钉选和导入器设置由当前已保存配置提供。
    let configured = migoto::for_check(game, &data)?;
    // 保留离线、换盘和入口错误供工作器呈现；只读取已登记的启动链。
    let (target, error) = match resolve_target(game, TargetPurpose::Check) {
        Ok(target) => (target, None),
        Err(error) => (None, Some(error)),
    };
    let task = target.as_ref().and_then(target_task);
    if let Some((_, task)) = configured.as_ref().zip(task) {
        migoto::local_mods::mode_workspace(game.0, (game.1, task), mode)?;
    }
    let mut migoto = migoto_snapshot((&data, task), configured, mode);
    match error.map_or_else(|| migoto_publisher_body(game, mode, target.as_ref()), Err) {
        Ok(body) => add_publisher_body(&mut migoto, body),
        Err(error) => migoto["targetError"] = json!(error.to_string()),
    }
    worker::run("migoto-check", &worker_input(profile, target, Some(migoto)), None)
}

fn options(profile: &Value) -> io::Result<Options> {
    let options = if profile.is_null() { Options::default() } else { Options::new(profile)? };
    options.launch.validate()?;
    Ok(options)
}

pub(super) fn validate_launch(launch: &Value) -> io::Result<()> {
    // 只发送启动分组，不复制配置里的媒体或准备游戏进程。
    match worker::run("validate", launch, None)? {
        Value::Null => Ok(()),
        Value::String(message) => Err(io::Error::new(io::ErrorKind::InvalidInput, message)),
        _ => Err(io::Error::other("启动配置字段类型或选项无效。")),
    }
}

pub(crate) fn deploy_migoto(input: &Value) -> io::Result<()> {
    worker::run("deploy-migoto", input, None).map(drop)
}

pub(super) fn inspect(game: (&Connection, &str), profile: Value, action: &str) -> io::Result<Value> {
    // 路径查询不检查玩家是否已应用风控前置，但必须与启动选择同一渠道入口。
    let launch = options(&profile)?.launch;
    let preview = action == "preview";
    let target = target(game, preview)?;
    let migoto = if preview { migoto_input(game, (&profile, &launch), target.as_ref())?.map(|(input, _)| input) } else { None };
    worker::run(action, &worker_input(profile, target, migoto), None)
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
        // 持有游戏租约后冻结配置，确认启动链可用之后才占用 Prefix 租约。
        let (migoto, workspace) = migoto_input(game, (&profile, &options.launch), target.as_ref())?.unzip();
        if let Some(deployment) = migoto.as_ref() {
            if let Some(reason) = deployment["deploymentError"].as_str() {
                return Err(io::Error::other(reason));
            }
            // 预览可展示缺少部署的配置，真正启动不能自动创建部署。
            if options.launch.migoto_mode == MigotoMode::Dx11
                && let Some(task) = target_task(deployment)
            {
                migoto::require_dx11(&UserDirs::current()?.data_dir(), task)?;
            }
        }
        let prefix = reserve_prefix(&profile, &options.launch.prefix, target.as_ref())?;
        // 原版 WWMI 只读取共享的已启用资源，不创建或检查停用的 Mod 树。
        if options.launch.migoto_mode == MigotoMode::Dx11
            && let Some(task) = workspace
        {
            migoto::local_mods::prepare_workspace(&task)?;
        }
        Ok(Self { lease, profile, prefix, target, migoto })
    }
}

fn launch(game: (&Connection, &str), load: impl FnOnce() -> io::Result<Option<Value>>, capture: &mut Capture<'_>) -> io::Result<Value> {
    // 保留租约直至 Node 完成，避免游戏或前缀在脚本执行期间被卸载、重建。
    let PreparedLaunch { lease, profile, target, prefix, migoto } =
        PreparedLaunch::new(game, load, capture).inspect_err(|error| capture.failed(Stage::Preparation, error))?;
    let session = Session::begin(std::iter::once(&lease).chain(prefix.iter().map(|(_, lock)| lock)))
        .inspect_err(|error| capture.failed(Stage::Preparation, error))?;
    let input = worker_input(profile, target, migoto);
    run_session(input, prefix.as_ref().map(|(path, _)| path.as_path()), (&session, capture))
}

fn run_session(mut input: Value, prefix: Option<&Path>, (session, capture): (&Session, &mut Capture<'_>)) -> io::Result<Value> {
    // 只有真实会话传递已锁前缀和诊断令牌；预览的工作器不会接管租约。
    input["lockedPrefix"] = json!(prefix);
    input["diagnostics"] = capture.settings(session.token());
    let result = worker::run("launch", &input, Some((session, capture)));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_dx12_modes_require_a_direct_registered_route() -> io::Result<()> {
        let db = Connection::open_in_memory().map_err(io::Error::other)?;
        let game = (&db, "example");
        let direct = json!({"entry":"example.exe","entryInPrefix":false,"prefixLauncher":null,"launcher":null});
        for mode in [MigotoMode::Zzmidx12, MigotoMode::WwmiDx12] {
            for target in [json!({"entryInPrefix":true}), json!({"prefixLauncher":{}}), json!({"launcher":{}})] {
                let error = migoto_publisher_body(game, mode, Some(&target)).unwrap_err();
                assert!(error.to_string().contains("发行方启动链"));
            }
            assert!(migoto_publisher_body(game, mode, Some(&direct))?.is_none());
        }
        Ok(())
    }
}
