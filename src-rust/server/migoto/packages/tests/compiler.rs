//! DXC 走独立的固定版本。覆盖旧清单升级、冻结恢复和单成员解包。

use super::*;
use sources::compiler::{ID, LIBRARY as DLL_NAME};

const COMPILER: &str = include_str!("../../../../tests/fixtures/overtone_compiler.toml");
const RUNTIME: &str = include_str!("../../../../tests/fixtures/overtone.toml");
const VERSION: &str = "v1.10.2611";

#[test]
fn overtone_compiler_requires_approved_mapping_and_frozen_archive() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    let original = format!("{WWMI}{RUNTIME}");
    write_manifest(&path, &original)?;
    // 旧清单不能自行选择微软 ZIP，补充映射后也不改变三件套的收据。
    rejects(releases(data.path(), ID), "Overtone")?;
    let old = serde_json::to_value(releases(data.path(), "overtone")?)?;
    let mapping = format!("{original}\n{COMPILER}");
    write_manifest(&path, &mapping)?;
    assert_eq!(serde_json::to_value(releases(data.path(), "overtone")?)?, old);
    let importers = sources::parse_importers(mapping.as_bytes())?;
    let importer = importers.first().context("没有游戏映射")?;
    let deps = serde_json::to_value(importer.capabilities())?;
    let dep = &deps[1]["dependencies"][1];
    assert_eq!((dep["role"].as_str(), dep["source"].as_str()), (Some("compiler"), Some(ID)));
    assert_eq!(dep["version"], VERSION);
    let pin = &serde_json::to_value(importer)?["overtone"]["compiler"];
    // 原生进程持有下载地址，工作器只见 DLL 摘要。
    let config = pin.as_object().context("缺少编译器配置")?;
    assert!(!config.contains_key("url"));
    assert_ne!(pin["sha256"], dep["sha256"]);
    // 映射、排队快照以及落盘的下载计划分别校验，不能用另一附件替换。
    rejects(sources::parse_importers(mapping.replace("/microsoft/", "/other/").as_bytes()), "Overtone")?;
    rejects(sources::parse_importers(mapping.replace("518cca72", "018cca72").as_bytes()), "Overtone")?;
    rejects(sources::parse_importers(format!("{WWMI}{COMPILER}").as_bytes()), "Overtone")?;
    // 退回旧清单后，历史任务仍能从入队快照恢复原地址。
    let (_, selected) = requested_install(data.path(), ID, VERSION)?;
    write_manifest(&path, &original)?;
    let mut plan = resolve_unless_cached(data.path(), (ID, VERSION), Some(selected))?.context("应产生编译器计划")?;
    let spec = plan.spec(0, data.path().join("archive.zip"))?;
    assert_eq!(spec.sources, ["https://github.com/microsoft/DirectXShaderCompiler/releases/download/v1.10.2611/dxc_2026_11_26.zip"]);
    assert_eq!(spec.expected_length, Some(32_522_444));
    assert_eq!(hex(spec.sha256.context("缺少附件摘要")?), dep["sha256"]);
    plan.runtime_sha256 = plan.zip.sha256;
    rejects(plan.spec(0, data.path().join("archive.zip")), "Overtone")?;
    Ok(())
}

#[test]
fn overtone_compiler_extracts_only_the_fixed_x64_member() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let payload = b"test x64 compiler";
    let digest: [u8; 32] = Sha256::digest(payload).into();
    // ZIP 目录使用反斜杠，其他架构和可执行文件不能进入发布目录。
    let entry = r"bin\x64\dxcompiler.dll";
    let other = r"bin\x86\dxcompiler.dll";
    let extract = |bytes| archive::extract_library(Cursor::new(bytes), root.path(), (DLL_NAME, &digest));
    assert!(extract(zip_entries(&[(other, payload)])?).is_err());
    assert!(extract(zip_entries(&[(r"..\dxcompiler.dll", payload)])?).is_err());
    let bytes = zip_entries(&[(other, b"wrong"), (entry, payload), (r"bin\x64\dxc.exe", b"unused")])?;
    extract(bytes)?;
    assert_eq!(fs::read_dir(root.path())?.count(), 1);
    // 目标目录只收到扁平的 DLL，不能引入 ZIP 内的目录结构。
    let published = fs::read(root.path().join(DLL_NAME))?;
    assert_eq!(published, payload);
    Ok(())
}

#[test]
#[ignore = "需要 SSMT4_TEST_DXC_ZIP 指向微软官方 Windows DXC 压缩包"]
fn overtone_compiler_rechecks_official_zip_and_cached_library() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    // 破坏性校验只操作测试的临时缓存，不写原始压缩包。
    let source = fs::File::open(std::env::var("SSMT4_TEST_DXC_ZIP")?)?;
    let plan = resolve(sources::compiler::source(VERSION)?, VERSION)?;
    publish(&open_existing(data.path())?, &plan, vec![source])?;
    // 缓存损坏后不可凭完整的历史回执继续发布或部署。
    assert!(contains_plan(data.path(), &plan)?);
    let files = cache::downloaded(data.path(), (ID, VERSION), plan.pinned_installer())?;
    assert_eq!(fs::read_dir(&files)?.count(), 1);
    fs::write(files.join(DLL_NAME), b"changed")?;
    rejects(cache::list(data.path(), ID), "SHA-256 不匹配")?;
    fs::remove_file(files.join(DLL_NAME))?;
    rejects(contains_plan(data.path(), &plan), "缺少 dxcompiler.dll")?;
    Ok(())
}
