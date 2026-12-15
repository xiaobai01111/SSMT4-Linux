//! 组合已有的普通导入器 ZIP 和独立受信原版插件，从清单经过冻结计划到离线撤销。

use super::*;
use crate::server::migoto::{MigotoMode, Options, dx12_deployment};

const CORE: &str = "nebula-layer";
const ADDON: &str = "wwmi-dx12";
// 这三项按相对路径字节排序，运行时只验收插件实际读取的文件。
const MEMBERS: &[(&str, &[u8])] = &[("wwmi_dx12.addon64", b"plugin"), ("wwmi_dx12.ini.seed", b"seed"), ("wwmi_dx12/asset.cso", b"asset")];

fn mapping(addon: &[u8]) -> String {
    let mut tree = Sha256::new();
    for (name, bytes) in MEMBERS {
        tree.update(format!("{name}\0{}\n", hex(Sha256::digest(bytes))));
    }
    let runtime = hex(tree.finalize());
    let pin = wwmi::original_package(addon.len() as u64, Sha256::digest(addon).into());
    // 兼容手动 ReShade 的旧发行版也能显式记录新的游戏相对路径。
    // 受管 ReShade 的独立授权另用随包发行表检验，不在这里构造虚假的安装器凭据。
    format!(
        r#"[[sources]]
id = "{CORE}"
name = "Nebula"
repo = "Demo/Core"
game_id = "saturn"
provider = "github_releases"
[sources.assets]
x86_64 = ["Core-{{version}}.zip"]
[sources.wwmi_dx12]
package = "{ADDON}"
runtime_sha256 = "{runtime}"
[sources.wwmi_session]
argument = "-newrender"
client_root = "Alt Game/Content"
{pin}"#
    )
}

fn core_plan(data: &Path, archive: &[u8]) -> anyhow::Result<PackagePlan> {
    let (installed, selected) = requested_install(data, CORE, TAG)?;
    assert!(!installed);
    let digest = hex(Sha256::digest(archive));
    // API 与 URL 保留完整标签，只有附件名按资源声明去掉小写 v。
    let release = json!({"tag_name": TAG, "published_at": PUBLISHED_AT, "draft": false,
        "assets": [{"name":"Core-7.4.2.zip", "state": "uploaded", "size":archive.len(), "digest":format!("sha256:{digest}")}]});
    let frozen = github::freeze_fixture(selected, TAG, release)?;
    let saved = serde_json::to_vec(&frozen)?;
    let mut plan: PackagePlan = serde_json::from_slice(&saved)?;
    let spec = plan.spec(0, data.join("target"))?;
    assert_eq!(spec.sources, ["https://github.com/Demo/Core/releases/download/v7.4.2/Core-7.4.2.zip"]);
    assert_eq!(spec.sha256, Some(Sha256::digest(archive).into()));
    // 新格式离线恢复必须有模板和原下载地址；不允许套用旧计划的隐式路由。
    plan.download_url = None;
    rejects(plan.validate(CORE, TAG), "缺少下载地址")?;
    plan.download_url = frozen.download_url;
    plan.repo = "LEKARSENTEN/WWMI-dx12".into();
    rejects(plan.validate(CORE, TAG), "受保护的发行方")?;
    plan.repo = frozen.repo;
    plan.asset_pattern = Some("Other-{version}.zip".into());
    rejects(plan.validate(CORE, TAG), "冻结模板")?;
    // 最后从真正持久化的未修改版本恢复，确保任何篡改都不会混入安装计划。
    Ok(serde_json::from_slice(&saved)?)
}

#[test]
fn versioned_archive_installs_offline_with_verified_dependency() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let data = root.path();
    let path = manifest(data)?;
    let core = zip_entries(&[("d3dx.ini", b"fixture"), ("Core/WWMI/package.ini", b"fixture")])?;
    let addon = zip_entries(MEMBERS)?;
    let config = mapping(&addon);
    // 先按清单生成两份真实传输计划，再移除路由。发布和部署均不得重新请求发行信息。
    let version = "version='1.0.2'\n";
    fs::write(&path, format!("{version}{RELEASES}{config}"))?;
    let plan = core_plan(data, &core)?;
    let (_, source) = requested_install(data, ADDON, TAG)?;
    let plugin = resolve_unless_cached(data, (ADDON, TAG), Some(source))?.context("预期未安装插件")?;
    fs::write(&path, format!("{version}{config}"))?;
    let destination = open_existing(data)?;
    // 等长的可解包 ZIP 也不能复用另一份附件的下载摘要。
    let wrong = zip_entries(&[("d3dx.ini", b"changed"), ("Core/WWMI/package.ini", b"fixture")])?;
    assert_eq!(core.len(), wrong.len());
    rejects(publish(&destination, &plan, vec![body(&wrong)?]), "SHA-256 不匹配")?;
    for (selected, bytes) in [(&plan, &core), (&plugin, &addon)] {
        publish(&destination, selected, vec![body(bytes)?])?;
        assert!(contains_plan(data, selected)?);
    }
    // 即使没有提供工作器环境，也要覆盖离线部署、校验和撤销的完整路径。
    check_deployment(data)
}

fn check_deployment(data: &Path) -> anyhow::Result<()> {
    let task = (data, "5");
    let mode = MigotoMode::try_from("wwmi-dx12".to_owned()).unwrap();
    let importer = sources::importers(data)?.pop().context("缺少自定义游戏映射")?;
    assert_eq!(importer.id, CORE);
    let bridge = data.join("bridge.exe");
    fs::write(&bridge, b"fixture")?;
    let options = Options { executable: bridge.to_string_lossy().into_owned(), ..Options::default() };
    let user = data.join("Game/5/Mod/DX12/Mods/visible.ini");
    fs::create_dir_all(data.join("Game/5/Mod/DX12/Mods"))?;
    fs::write(&user, b"untouched")?;
    // 另一模式的文件没有本次部署的归属，创建和撤销都必须避开它。
    let sibling = data.join("3DMigoto/dx12/5/dx12");
    fs::create_dir_all(&sibling)?;
    fs::write(sibling.join("keep"), b"sibling")?;
    // 故意使用下载缓存版本，不能以本地目录代替新导入器的核心包。
    let choice = (&importer, &options);
    let install = || dx12_deployment::deploy(task, choice, (mode, TAG));
    let core = downloaded(data, CORE, TAG)?;
    let ini = core.join("d3dx.ini");
    // 即使回执匹配，部署仍须核对缓存的实际正文。
    fs::remove_file(&ini)?;
    rejects(install(), "d3dx.ini")?;
    fs::write(&ini, b"fixture")?;
    install()?;
    let links = dx12_deployment::load(task, mode, choice)?;
    assert_eq!(links["wwmiCoreDirectory"], json!(core));
    assert_eq!(links["wwmiDx12Files"], json!(downloaded(data, ADDON, TAG)?));
    dx12_deployment::undeploy(data, task.1, mode)?;
    rejects(dx12_deployment::load(task, mode, choice), "部署资源")?;
    // 逐项检查刚才部署时可能被错误覆盖的原有文件，同时确认下载缓存仍可复用。
    for (path, expected) in [(user, "untouched"), (sibling.join("keep"), "sibling"), (ini, "fixture")] {
        let actual = fs::read(&path)?;
        assert_eq!(actual, expected.as_bytes(), "撤销后文件变化：{}", path.display());
    }
    Ok(())
}

#[test]
fn publication_validates_each_explicit_zip_pattern() -> anyhow::Result<()> {
    let game = "version = '1.0.3'\n[[sources]]\nid='nebula'\nname='Nebula'\nrepo='Demo/Core'\ngame_id='saturn'\n";
    // 一份只描述游戏映射的清单没有网络能力，仍然可读。
    assert_eq!(sources::validate_sources(game.as_bytes())?, None);
    let current = format!("{game}provider='github_releases'\n[sources.assets]\nx86_64=['Core-{{tag}}.zip','Core-{{version}}.zip']\n");
    assert_eq!(sources::validate_sources(current.as_bytes())?, None);
    // 首个候选合法也不能掩盖后续的非法占位符、混用模板或路径越界。
    for invalid in ["Core-{version}-{tag}.zip", "Core-{version}-{version}.zip", "Core-{anything}.zip", "../Core-{tag}.zip", "Core.zip"] {
        let modified = current.replace("Core-{version}.zip", invalid);
        rejects(sources::validate_sources(modified.as_bytes()), "x86_64")?;
    }
    Ok(())
}

#[test]
fn current_proxy_dependencies_require_explicit_matching_archives() -> anyhow::Result<()> {
    let game = ZZMI.replace("zzmi", "sky-proxy");
    let version = "version='1.0.3'\n";
    let mapping = format!("{version}{game}dx12_package='projectbunny'\n{DLL}");
    let pin = package(TAG, 42, [1; 32]);
    let active = format!("{mapping}{pin}");
    // 无论导入器如何命名，新版声明不能无提示切换到本机手动 DLL。
    let importers = sources::parse_importers(active.as_bytes())?;
    assert_eq!(importers[0].bunny_pin, Some((42, [1; 32])));
    let invalid = [
        mapping.clone(),
        format!("{mapping}{}", package(NEXT, 42, [2; 32])),
        active.replace("dx12_package='projectbunny'", ""),
        active.replace("dx12_package='projectbunny'", "dx12_package='other'"),
    ];
    for config in invalid {
        assert!(sources::parse_importers(config.as_bytes()).is_err(), "{config}");
    }
    // 历史资源只登记 DLL 时保留原有手动路径，无下载包授权。
    let old = format!("version='1.0.2'\n{game}{DLL}");
    assert!(sources::parse_importers(old.as_bytes())?[0].bunny_pin.is_none());
    Ok(())
}
