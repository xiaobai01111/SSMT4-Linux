//! 用小型 ZIP 验证原版的官方来源、冻结附件和离线回执，无需联网。

use super::*;
use crate::server::{download::MemberPlan, migoto::downloads::Frozen};

const ORIGINAL_ID: &str = "wwmi-dx12";
const ORIGINAL_PACKAGE: &str = r#"
[[sources]]
id = "wwmi-dx12"
name = "WWMI-DX12"
repo = "lekarsenten/wwmi-dx12"
provider = "github_releases"
[sources.assets]
x86_64 = ["wwmi-dx12-{version}.zip"]
"#;
const RUNTIME_HASH: [u8; 32] = [3; 32];

// 原版和 RT 状态沿用同一条测试游戏登记，两者的能力仍然独立。
pub(super) fn original_mapping() -> String {
    format!("{WWMI}{WWMI_STATUS}[sources.wwmi_dx12]\npackage = '{ORIGINAL_ID}'\nruntime_sha256 = '{}'\n", hex(RUNTIME_HASH))
}

// 运行时摘要来自游戏映射，ZIP 摘要来自单独的下载来源。
pub(super) fn original_package(size: u64, digest: [u8; 32]) -> String {
    format!(
        "{ORIGINAL_PACKAGE}[sources.pinned]\nversion = '{TAG}'\nsize = {size}\nsha256 = '{}'\npublished_at = '{PUBLISHED_AT}'\n",
        hex(digest)
    )
}

#[test]
fn wwmi_original_maps_only_the_registered_game_and_retains_rt_and_project_bunny_metadata() -> anyhow::Result<()> {
    let mapping = original_mapping();
    let original = original_package(42, [1; 32]);
    let bunny = package(TAG, 43, [2; 32]);
    // 原版包先出现，但不能占用游戏条目或被误认为 ProjectBunny。
    let all = format!("{mapping}{original}{ZZMI}{DLL}{bunny}");
    let importers = serde_json::to_value(sources::parse_importers(all.as_bytes())?)?;
    assert_eq!(importers.as_array().map(Vec::len), Some(2));
    assert_eq!(importers[0]["gameId"], "waves-fixture");
    assert_eq!(
        importers[0]["wwmiDx12"],
        json!({"package":ORIGINAL_ID,"version":TAG,"size":42,"sha256":hex([1; 32]),"runtimeSha256":hex(RUNTIME_HASH)})
    );
    assert_eq!(importers[0]["dx12Status"], json!({"importer":"wwmi-dx12-rt","version":"v1.0.8"}));
    let cross_game_backends = (importers[0].get("dx12"), importers[1].get("wwmiDx12"));
    assert_eq!(cross_game_backends, (None, None));
    assert_eq!(importers[1]["dx12"]["package"], PACKAGE_ID);
    // 即使原版标签仍匹配，修改后的 ProjectBunny 标签也不能授权同名部署。
    let changed_bunny = package(NEXT, 43, [2; 32]);
    let changed = sources::parse_importers(format!("{mapping}{original}{ZZMI}{DLL}{changed_bunny}").as_bytes())?;
    let changed = serde_json::to_value(changed)?;
    let stale_pin = changed[1]["dx12"].get("package");
    assert!(stale_pin.is_none());
    // 移除 RT 状态，确保游戏绑定和导入器身份由原版映射自身校验。
    let original_only = all.replace(WWMI_STATUS, "");
    for (bad, reason) in [
        (mapping.clone(), "缺少独立的发行包来源"),
        (original_only.replace("game_id = \"waves-fixture\"", ""), "原版游戏或发行包映射无效"),
        (original_only.replace("id = \"wwmi\"", "id = \"xxmi-libs\""), "公共库不能登记游戏"),
        (format!("{mapping}{DLL}{original}"), "ProjectBunny DX12"),
        (all.replace("package = 'wwmi-dx12'", "package = 'wwmi-dx12-rt'"), "原版游戏或发行包映射无效"),
        (all.replace("package = 'wwmi-dx12'", "package = 'projectbunny'"), "原版游戏或发行包映射无效"),
        (all.replace("package = 'wwmi-dx12'", "package = 'unknown'"), "原版游戏或发行包映射无效"),
        (format!("{mapping}reshade = 'reshade-addon'\n{original}"), "缺少完整附加组件发行包"),
        (format!("{mapping}reshade = 'other'\n{original}"), "原版游戏或发行包映射无效"),
        (all.replace("lekarsenten/wwmi-dx12", "other/wwmi-dx12"), "固定的官方 ZIP"),
        (all.replace("wwmi-dx12-{version}.zip", "wwmi-dx12-{tag}.zip"), "固定的官方 ZIP"),
    ] {
        rejects(sources::parse_importers(bad.as_bytes()), reason)?;
    }
    Ok(())
}

#[test]
fn wwmi_original_follows_the_active_game_binding() -> anyhow::Result<()> {
    use crate::server::{database::Database, migoto::for_check};

    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    let db = Database::open_at(&data.path().join("db.sqlite3"))?;
    let db = db.read_connection()?;
    let lookup = |game: &str| for_check((db, game), data.path());
    let active = format!("{}{}", original_mapping(), original_package(42, [1; 32]));
    write_manifest(&path, &active)?;
    let (before, _) = lookup("waves-fixture")?.context("未找到初始映射")?;
    let pin = before.wwmi_dx12.context("初始映射缺少原版发行包")?;
    // 在同一数据库中只修改活动清单。旧游戏和无关游戏都不能继承绑定。
    write_manifest(&path, active.replace("waves-fixture", "aurora-test"))?;
    let (after, _) = lookup("aurora-test")?.context("未找到重新绑定的导入器")?;
    assert_eq!(after.id, "wwmi");
    assert_eq!(after.game_id, "aurora-test");
    assert_eq!(serde_json::to_value(after.wwmi_dx12)?, serde_json::to_value(pin)?);
    assert!(lookup("waves-fixture")?.is_none());
    assert!(lookup("unrelated")?.is_none());
    Ok(())
}

#[test]
fn wwmi_original_rejects_invalid_or_ambiguous_bindings() -> anyhow::Result<()> {
    let mapping = original_mapping();
    let active = format!("{mapping}{}", original_package(42, [1; 32]));
    // 已声明的 ID 由通用登记校验拒绝，不能误报为发行包不匹配。
    for game in ["", "two words", "Upper", "a/b", &"a".repeat(97)] {
        let invalid = active.replace("waves-fixture", game);
        rejects(sources::parse_importers(invalid.as_bytes()), "game_id 无效")?;
    }
    let duplicate_game = ZZMI.replace("zenless-fixture", "waves-fixture");
    rejects(sources::parse_importers(format!("{active}{duplicate_game}").as_bytes()), "重复登记了导入器")?;
    // 不同游戏仍需不同的导入器 ID，不能按清单顺序选取第一个映射。
    for second in [WWMI, &mapping] {
        let duplicate = second.replace("waves-fixture", "aurora-test");
        rejects(sources::parse_importers(format!("{active}{duplicate}").as_bytes()), "导入器 ID 重复")?;
    }
    Ok(())
}

#[test]
fn original_can_share_an_approved_package_without_consuming_credentials() -> anyhow::Result<()> {
    let mapping = original_mapping();
    let second = mapping.replace("id = \"wwmi\"", "id = \"storm-layer\"").replace("waves-fixture", "storm");
    let pin = original_package(42, [1; 32]);
    let active = format!("version='1.0.2'\n{mapping}{second}{pin}");
    // 一份 ZIP 与多个游戏关联时，每份映射都可投影相同凭据，老版仍按入口推导布局。
    let mapped = serde_json::to_value(sources::parse_importers(active.as_bytes())?)?;
    assert_eq!(mapped[1]["id"], "storm-layer");
    assert_eq!(mapped[1]["wwmiDx12"], mapped[0]["wwmiDx12"]);
    assert_eq!(mapped[1]["wwmiSession"], json!({"argument":"-dx12", "clientRoot":null}));
    rejects(sources::parse_importers(active.replace("1.0.2", "1.0.3").as_bytes()), "wwmi_session")?;
    Ok(())
}

#[test]
fn wwmi_original_package_uses_the_exact_vless_asset_and_requires_a_matching_offline_receipt() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    // 两个归档都能解包且长度相同；只有 SHA-256 可以区分它们。
    let zip =
        |payload: &[u8]| zip_entries(&[("wwmi_dx12.addon64", payload), ("wwmi_dx12.ini.seed", b"seed"), ("wwmi_dx12/asset.cso", b"asset")]);
    let archive = zip(b"first")?;
    let altered = zip(b"other")?;
    assert_eq!(archive.len(), altered.len());
    let size = archive.len() as u64;
    let digest = Sha256::digest(&archive).into();
    let manifest = format!("{}{}", original_mapping(), original_package(size, digest));
    write_manifest(&path, &manifest)?;
    let rows = |action| -> anyhow::Result<Value> {
        Ok(serde_json::to_value(package_rows(data.path(), action, Request { source: ORIGINAL_ID.into(), version: None })?)?)
    };
    // 可离线列出固定发行，但只有已发布的收据能证明安装。
    assert_eq!(rows("releases")?, json!([{"version":TAG,"size":size,"publishedAt":PUBLISHED_AT,"sha256":hex(digest),"downloadable":true}]));
    let (installed, selected) = requested_install(data.path(), ORIGINAL_ID, TAG)?;
    assert!(!installed);
    rejects(requested_install(data.path(), ORIGINAL_ID, NEXT), "不支持所请求的发行标签")?;
    // 冻结的传输必须同时携带清单里的 ZIP 长度与摘要。
    let mut plan = resolve_unless_cached(data.path(), (ORIGINAL_ID, TAG), Some(selected))?.context("原版缓存应为空")?;
    let target = data.path().join("archive.zip");
    let spec = plan.spec(0, target.clone())?;
    assert_eq!(spec.sources, ["https://github.com/lekarsenten/wwmi-dx12/releases/download/v7.4.2/wwmi-dx12-7.4.2.zip"]);
    assert_eq!((spec.expected_length, spec.sha256), (Some(size), Some(digest)));
    // 标签保留 v，但只有原版来源可以使用不带 v 的确切附件名。
    plan.source = "wwmi".into();
    rejects(plan.spec(0, target.clone()), "ZIP 附件无效")?;
    plan.source = ORIGINAL_ID.into();
    let name = std::mem::replace(&mut plan.zip.name, format!("{ORIGINAL_ID}-{TAG}.zip"));
    rejects(plan.spec(0, target), "固定的官方 ZIP")?;
    plan.zip.name = name;

    // 同长度的错误附件不得留下任何可枚举的发布回执。
    let root = open_existing(data.path())?;
    rejects(publish(&root, &plan, vec![body(&altered)?]), "SHA-256 不匹配")?;
    assert_eq!(rows("local")?, json!([]));
    publish(&root, &plan, vec![body(&archive)?])?;
    let (installed, selected) = requested_install(data.path(), ORIGINAL_ID, TAG)?;
    assert!(installed);
    assert!(resolve_unless_cached(data.path(), (ORIGINAL_ID, TAG), Some(selected))?.is_none());
    // 活动清单消失后仍可读取已发布收据和由快照冻结的安装路径。
    fs::remove_file(path)?;
    assert_eq!(rows("local")?, json!([{"version":TAG,"size":size,"publishedAt":PUBLISHED_AT,"sha256":hex(digest)}]));
    assert!(contains_plan(data.path(), &plan)?);
    let mut importers = sources::parse_importers(manifest.as_bytes())?;
    let original = importers.remove(0).wwmi_dx12.context("有效映射应包含原版 DTO")?;
    let files = original.files(data.path())?;
    assert_eq!(files, data.path().join("3DMigoto/packages").join(ORIGINAL_ID).join(TAG).join("files"));
    // 旧收据不能替代同标签的另一份 ZIP，也不能掩盖运行时缺件。
    rejects(addon_files(data.path(), (ORIGINAL_ID, TAG), (size, &[0; 32])), "缓存收据与所请求的 ZIP 不符")?;
    fs::remove_file(files.join("wwmi_dx12.ini.seed"))?;
    rejects(original.files(data.path()), "缺少 wwmi_dx12.ini.seed")?;
    Ok(())
}

#[test]
fn reshade_direct_release_requires_bundled_route_and_pins() -> anyhow::Result<()> {
    // 从随包信任表取真实固定值，不让测试的活动清单为自己授权。
    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    let id = sources::RESHADE_ADDON;
    let version = "6.8.0";
    let policy: toml::Value = crate::server::migoto::catalog_fixture()?;
    let source = policy["sources"].as_array().unwrap().iter().find(|entry| entry["id"].as_str() == Some(id)).unwrap();
    let pin = &source["pinned"];
    let direct = &pin["direct"];
    let url = direct["url"].as_str().unwrap();
    let sha256 = pin["sha256"].as_str().unwrap();
    let runtime = direct["runtime_sha256"].as_str().unwrap();
    let mut direct_config = toml::Table::new();
    direct_config.insert("sources".into(), toml::Value::Array(vec![source.clone()]));
    let packages = format!("{}{}", original_package(42, [1; 32]), toml::to_string(&direct_config)?);
    check_current_sessions(&packages)?;
    let manual_manifest = format!("{}{packages}", original_mapping());
    let manifest = format!("{}reshade = \"{id}\"\n{packages}", original_mapping());
    write_manifest(&path, &manifest)?;

    let size = 4_318_424;
    let digest: [u8; 32] = crate::server::game_install::transfer::decode(sha256)?;
    let mut importers = sources::parse_importers(manifest.as_bytes())?;
    let original = importers.remove(0).wwmi_dx12.context("缺少 WWMI-DX12 原版")?;
    assert_eq!(serde_json::to_value(&original)?["reshade"], json!({"version":version,"size":size,"sha256":sha256,"runtimeSha256":runtime}));
    rejects(original.reshade_library(data.path()).context("已登记的 ReShade 不能回退到手动安装")?, "ReShade 完整版 6.8.0")?;
    // 未登记受管 ReShade 的旧映射仍可沿用手动安装。
    let manual = sources::parse_importers(manual_manifest.as_bytes())?.into_iter().next().and_then(|entry| entry.wwmi_dx12);
    assert!(manual.context("缺少旧版原版映射")?.reshade_library(data.path()).is_none());

    assert_eq!(
        serde_json::to_value(releases(data.path(), id)?)?,
        json!([{"version":version,"size":size,"publishedAt":pin["published_at"].as_str(),"downloadable":true,"sha256":sha256}])
    );
    rejects(requested_install(data.path(), id, "6.8.1"), "不支持所请求的发行标签")?;
    let (installed, selected) = requested_install(data.path(), id, version)?;
    assert!(!installed);
    let tasks = data.path().join("cache");
    fs::create_dir_all(tasks.join("1"))?;
    Frozen::new_queued(&tasks, 1, (selected, version))?;

    // 分别替换地址和两个摘要，以发现只验证部分固定凭据的回归。
    let foreign = format!("https://foreign.example/{}", sources::direct_name(url)?);
    for edited in [manifest.replace(url, &foreign), manifest.replace(sha256, &hex([1; 32])), manifest.replace(runtime, &hex([2; 32]))] {
        write_manifest(&path, &edited)?;
        rejects(requested_install(data.path(), id, version), "固定的官方完整附加组件安装器")?;
    }
    let mut queued = Frozen::find(&tasks, 1)?.context("未恢复 ReShade 排队意图")?;
    let mut plan = queued.resolve_package(data.path())?.context("ReShade 缓存应为空")?;
    // 等长的错误安装器不能进入 ZIP 解析或缓存发布。
    let wrong = tempfile::tempfile()?;
    wrong.set_len(size)?;
    rejects(publish(&open_existing(data.path())?, &plan, vec![wrong]), "官方安装器 SHA-256 不匹配")?;
    assert!(cache::list(data.path(), id)?.is_empty());
    let trusted = plan.download_url.replace(foreign);
    rejects(plan.spec(0, data.path().join("wrong")), "固定的官方完整附加组件安装器")?;
    plan.download_url = trusted;
    // 恢复使用冻结的官方地址，不读取上面被篡改过的活动清单。
    queued.freeze(plan, 2)?;

    let recovered = Frozen::load(&tasks, 1)?;
    let spec = recovered.spec(0)?;
    assert_eq!(spec.sources, [url]);
    assert_eq!((spec.expected_length, spec.sha256, spec.launcher_installer), (Some(size), Some(digest), false));
    assert!(recovered.spec(1).is_err());
    Ok(())
}

// 同一份受管依赖服务多个不同导入器，布局和渲染参数仍由各自的游戏映射提供。
fn check_current_sessions(packages: &str) -> anyhow::Result<()> {
    let config = "[sources.wwmi_session]\nargument='-newrender'\nclient_root='Alt Game/Content'\n";
    let mapping = format!("{}reshade='reshade-addon'\n{config}", original_mapping());
    let other =
        mapping.replace("id = \"wwmi\"", "id = \"nebula-layer\"").replace("waves-fixture", "storm").replace("Alt Game/Content", "Client");
    let active = format!("version='1.0.3'\n{mapping}{other}{packages}");
    let mapped = serde_json::to_value(sources::parse_importers(active.as_bytes())?)?;
    assert_eq!(mapped[1]["wwmiDx12"], mapped[0]["wwmiDx12"]);
    assert_eq!(mapped[1]["wwmiDx12"]["reshade"]["version"], "6.8.0");
    assert_eq!(mapped[0]["wwmiSession"], json!({"argument":"-newrender", "clientRoot":"Alt Game/Content"}));
    assert_eq!(mapped[1]["wwmiSession"]["clientRoot"], "Client");

    // 只破坏其中一条映射；同组合法参数和依赖不能成为另一条的回退值。
    let invalid_session = |bad: String, reason: &str| rejects(sources::parse_importers(bad.as_bytes()), reason);
    invalid_session(active.replace(config, ""), "wwmi_session")?;
    invalid_session(active.replace("reshade='reshade-addon'", ""), "受管依赖")?;
    invalid_session(active.replace("-newrender", "-a -b"), "wwmi_session")?;
    invalid_session(active.replace("argument=", "script="), "script")?;
    // 兼容旧版缺表的行为不允许在已声明的表内省略根目录。
    invalid_session(active.replace("client_root='Alt Game/Content'", ""), "client_root")?;
    for invalid in ["", "../external", "C:/Client", "/absolute", "Client/", "aux", "a//b"] {
        invalid_session(active.replace("Alt Game/Content", invalid), "client_root")?;
    }
    Ok(())
}
