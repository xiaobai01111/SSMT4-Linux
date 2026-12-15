//! 从资源登记到离线文件的边界；不运行 Windows 程序，也不依赖玩家数据。
use super::{PROJECT_BUNNY, SOURCES, importers, parse_importers};
use anyhow::Context;
use serde_json::json;
use std::{fs, io::ErrorKind, path::Path};

// 此处摘要针对发行 ZIP 中的 CRLF 原件，不是 Git 工作树中的文本。
const ADAPTER: &str = r#"
    [sources.dx12.adapter]
    id = "zzmidx12"
    version = "V0.1.0"
    sha256 = "c7d1c9eb82fc6b547e3950e16e98033f22edb7112cac3555fca17605d0024c06"
"#;

// 包可以独立发布，因此夹具不能靠第二份 game_id 将其绑定到游戏。
const ADAPTER_PACKAGE: &str = r#"
    [[sources]]
    id = "zzmidx12"
    name = "ZZMIDX12"
    provider = "github_releases"
    repo = "StarBobis/ZZMIDX12-Package"
    [sources.assets]
    x86_64 = ["ZZMIDX12-Package-{tag}.zip"]
"#;

const VULKAN: &str = r#"
    [[sources]]
    id = "efmi"
    name = "EFMI"
    repo = "example/efmi"
    game_id = "game-c"
    [sources.vulkan]
    importer = "efmi-vulkan"
    version = "v0.2.1"
"#;

// 故意使用与正式发行不同的游戏 ID，按导入器登记而不是游戏名验证映射。
fn adapter_sources() -> String {
    let games = SOURCES.replace("id = \"b\"", "id = \"zzmi\"");
    format!("{games}{PROJECT_BUNNY}{ADAPTER}{ADAPTER_PACKAGE}{VULKAN}")
}

#[test]
fn migoto_only_exposes_explicit_adapter_and_vulkan_metadata() -> anyhow::Result<()> {
    let sources = adapter_sources();
    let mapped = parse_importers(sources.as_bytes())?;
    let [dx11, zzmi, efmi] = mapped.as_slice() else { anyhow::bail!("only the three game-bound sources should be projected") };
    assert_eq!(dx11.game_id, "game-a");
    assert!(dx11.dx12.is_none());
    // 两种 DX12 选项共享代理库，但只有显式声明的选项使用这份 INI。
    let dx12 = serde_json::to_value(&zzmi.dx12)?;
    assert_eq!(dx12["importer"], "projectbunny");
    assert_eq!(dx12["adapter"]["id"], "zzmidx12");
    assert_eq!(dx12["adapter"]["version"], "V0.1.0");
    assert_eq!(serde_json::to_value(&efmi.vulkan)?, json!({"importer":"efmi-vulkan","version":"v0.2.1"}));
    assert!(efmi.dx12.is_none());

    // 仅同步下载来源不等于某款游戏已经选择或支持该适配器。
    let package_only = format!("{SOURCES}{PROJECT_BUNNY}{ADAPTER_PACKAGE}");
    let mapped = parse_importers(package_only.as_bytes())?;
    assert!(mapped.iter().all(|source| source.dx12.as_ref().is_none_or(|dx12| dx12.adapter.is_none())));
    // 改来源、标签、附件名或文件名都不能为现有工作区换一套启动材料。
    for invalid in [
        sources.replace(ADAPTER_PACKAGE, ""),
        sources.replace("V0.1.0", "v0.1.0"),
        sources.replace("c7d1c9eb", "unpinned"),
        sources.replace("StarBobis", "different-owner"),
        sources.replace("ZZMIDX12-Package-{tag}.zip", "other-{tag}.zip"),
        sources.replace("name = \"ZZMIDX12\"", "name = \"ZZMIDX12\"\n    game_id = \"wrong-game\""),
        sources.replace("version = \"V0.1.0\"", "version = \"V0.1.0\"\n    ini = \"/unmanaged/d3dx.ini\""),
        format!("{sources}{PROJECT_BUNNY}"),
        sources.replace("importer = \"efmi-vulkan\"", "importer = \"runnable-vulkan\""),
    ] {
        assert!(parse_importers(invalid.as_bytes()).is_err(), "{invalid}");
    }
    // 改名不改变授权；即使换为原来专属的 ID 也只看声明和兼容组合。
    let renamed = sources.replace("id = \"zzmi\"", "id = \"wwmi\"").replace("id = \"efmi\"", "id = \"cloud-mi\"");
    let mapped = serde_json::to_value(parse_importers(renamed.as_bytes())?)?;
    assert_eq!(mapped[1]["dx12"], dx12);
    assert_eq!(mapped[2]["vulkan"]["importer"], "efmi-vulkan");
    let denied_dx12 = mapped[2].get("dx12");
    assert!(denied_dx12.is_none());
    let alias = ADAPTER_PACKAGE.replace("id = \"zzmidx12\"", "id = \"other\"");
    let error = parse_importers(alias.as_bytes()).expect_err("受保护来源不得改挂到普通 ID");
    assert!(error.to_string().contains("受保护的发行方"));
    Ok(())
}

fn write_fixture(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let written = fs::write(path, bytes);
    written.with_context(|| format!("写入测试文件 {}", path.display()))
}

fn publish_receipt(path: &Path, tag: &str) -> anyhow::Result<()> {
    let record = json!({"source":"zzmidx12","version":{"version":tag,"size":42,"publishedAt":"2026-01-01T00:00:00Z"}});
    write_fixture(path, &serde_json::to_vec(&record)?)
}

#[test]
fn migoto_resolves_only_the_exact_published_adapter_offline() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let resource = data.path().join("resource/3DMigoto");
    fs::create_dir_all(&resource)?;
    write_fixture(&resource.join("sources.toml"), adapter_sources().as_bytes())?;
    let adapter = importers(data.path())?
        .into_iter()
        .find(|importer| importer.game_id == "game-b")
        .and_then(|importer| importer.dx12)
        .and_then(|dx12| dx12.adapter)
        .context("missing adapter metadata for the mapped game")?;
    let version = data.path().join("3DMigoto/packages/zzmidx12/V0.1.0");
    let files = version.join("files");
    fs::create_dir_all(&files)?;
    let ini = files.join("d3dx.ini");
    // 正文提前落盘而发布失败的情况下，这个文件仍不是可复用的安装。
    write_fixture(&ini, b"fixture\n")?;
    let resolve = || adapter.ini(data.path());
    assert_eq!(resolve().expect_err("unpublished payload must not be resolved").kind(), ErrorKind::NotFound);

    let receipt = version.join("receipt.json");
    // 文件和版本号数字相同，也不能忽略发行标签的大小写。
    publish_receipt(&receipt, "v0.1.0")?;
    assert!(resolve().expect_err("receipt tag must match exactly").to_string().contains("缓存收据与发行版本不符"));
    publish_receipt(&receipt, "V0.1.0")?;
    assert_eq!(resolve()?, ini);

    // 磁盘不完整时保留原收据，但不能把丢失的文件交给 Bridge。
    fs::remove_file(&ini)?;
    assert!(resolve().expect_err("receipt alone is insufficient").to_string().contains("缺少根目录 d3dx.ini"));
    Ok(())
}
