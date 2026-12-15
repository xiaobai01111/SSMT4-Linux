//! 三个 DLL 只占一个下载任务。冻结后恢复不能重新选取地址，也不读取活动映射。

use super::wwmi::{original_mapping, original_package};
use super::*;
use crate::server::{
    download::MemberPlan,
    migoto::{
        downloads::Frozen,
        sources::overtone::{FILES, ID},
    },
};

const EXPORT: &str = include_str!("../../../../tests/fixtures/overtone.toml");
const VERSION: &str = "26.1211.0";

#[test]
fn overtone_has_an_independent_managed_source() -> anyhow::Result<()> {
    let pin = EXPORT;
    // 与原版共存，不能改变先前保存的模式身份或把两个依赖集合并。
    let mapping = original_mapping().replace(WWMI_STATUS, pin);
    let all = format!("{mapping}{}", original_package(42, [1; 32]));
    let importers = sources::parse_importers(all.as_bytes()).context("加载 Overtone 和原版的合并清单")?;
    let importer = importers.first().context("合并清单未输出游戏导入器")?;
    let view = serde_json::to_value(importer).context("序列化原生库登记")?;
    // 旧版状态应完全省略，不能同时映射到新旧选择器。
    assert!(!view.as_object().context("导入器必须为对象")?.contains_key("dx12Status"));
    assert_eq!(view["overtone"]["dxgiSha256"], hex(sources::overtone::release(VERSION)?.members()[0].sha256));
    let modes = serde_json::to_value(importer.capabilities()).context("序列化模式依赖")?;
    assert_eq!(modes[1]["mode"], "wwmi-dx12");
    // 界面只收到一个整组摘要，不能自行指定 DLL 的下载地址。
    let selected = sources::overtone::release(VERSION)?.pin()?;
    assert_eq!(
        modes[2],
        json!({"mode":ID,"workspace":"dx12","dependencies":[{
            "role":ID,"source":ID,"version":VERSION,"size":55_116_288,"sha256":hex(selected.sha256)
        }]})
    );
    // 字段将用于 Windows 目录名与 INI 节名，必须在发布快照前拒绝分隔符。
    for bad in [
        all.replace("Example Game", "../Mods"),
        all.replace("game = \"fixture\"", "game = \"fixture]\""),
        all.replace("\"-dx12\"", "\"-dx12 -other\""),
        all.replace("https://", "file://"),
        all.replace("github.com", "example.invalid"),
        all.replace(VERSION, "26.1212.0"),
        all.replace(&hex(sources::overtone::release(VERSION)?.members()[2].sha256), &hex([4; 32])),
        all.replace("id = \"wwmi\"", "id = \"overtone\""),
        format!("{WWMI}{pin}{WWMI_STATUS}"),
        format!("{WWMI}{pin}{DLL}"),
    ] {
        rejects(sources::parse_importers(bad.as_bytes()), "Overtone")?;
    }
    Ok(())
}

#[test]
fn overtone_freezes_three_official_files_and_refuses_partial_publication() -> anyhow::Result<()> {
    let data = tempfile::tempdir()?;
    let path = manifest(data.path())?;
    write_manifest(&path, format!("{WWMI}{EXPORT}"))?;
    // 固定版本查询不需要联网，也不能被切换为另一个有效的语义化版本。
    let rows = serde_json::to_value(releases(data.path(), ID)?)?;
    assert_eq!(rows[0]["size"], 55_116_288);
    assert_eq!(rows[0]["version"], VERSION);
    assert_eq!(rows[0]["downloadable"], true);
    rejects(requested_install(data.path(), ID, "26.1212.0"), "不支持所请求的发行标签")?;
    let (_, selected) = requested_install(data.path(), ID, VERSION)?;
    let tasks = data.path().join("cache");
    fs::create_dir_all(tasks.join("1"))?;
    Frozen::new_queued(&tasks, 1, (selected, VERSION))?;
    // 受信来源随任务保存，活动清单被替换后仍应交付三个固定附件。
    write_manifest(&path, WWMI)?;
    let mut queued = Frozen::find(&tasks, 1)?.context("未恢复 Overtone 队列")?;
    let mut plan = queued.resolve_package(data.path())?.context("空缓存应产生下载计划")?;
    assert_eq!((plan.members(), plan.total()), (3, 55_116_288));
    // 同一组来源声明决定磁盘叶名及下载内容，不能借越界编号读取其他附件。
    for (index, name) in artifacts::files()?.into_iter().enumerate() {
        assert_eq!(plan.leaf(index)?, name);
        assert_eq!(plan.member(index)?.name, name);
    }
    assert!(plan.leaf(usize::MAX).is_err());
    // 向计划中附加另一个下载入口必须失败，即使全部摘要都未改动。
    plan.download_url = Some("https://example.invalid/asset".into());
    rejects(plan.spec(0, data.path().join("foreign")), "Overtone")?;
    plan.download_url = None;
    queued.freeze(plan, 2)?;
    // 按磁盘日志恢复，验证每个子编号对应的确切文件名、长度和来源。
    let recovered = Frozen::load(&tasks, 1)?;
    for (index, name) in FILES.iter().enumerate() {
        let spec = recovered.spec(index)?;
        assert!(spec.target.ends_with(name));
        assert_eq!(spec.sources, [format!("https://github.com/tonewright/overtone-releases/releases/download/runtime-v{VERSION}/{name}")]);
        assert_eq!(spec.expected_length, Some([55_060_480, 39_936, 15_872][index]));
        assert_eq!(spec.sha256, Some(sources::overtone::release(VERSION)?.members()[index].sha256));
        assert!(!spec.launcher_installer);
    }
    assert!(recovered.spec(3).is_err());
    // 无论缺件还是正文错误，均不能产生可枚举或可部署的版本。
    let root = open_existing(data.path())?;
    let frozen = recovered.package().context("缺失冻结计划")?;
    rejects(publish(&root, frozen, vec![]), "附件与计划不符")?;
    let wrong = tempfile::tempfile()?;
    wrong.set_len(55_060_480)?;
    rejects(publish(&root, frozen, vec![wrong, body(b"x")?, body(b"y")?]), "SHA-256 不匹配")?;
    assert!(!data.path().join("3DMigoto/packages/overtone").exists());
    assert!(cache::list(data.path(), ID)?.is_empty());
    assert!(!contains_plan(data.path(), frozen)?);
    Ok(())
}

#[test]
#[ignore = "需要 SSMT4_TEST_OVERTONE_DIR 指向官方发行的三个 DLL"]
fn overtone_publishes_and_rechecks_official_members() -> anyhow::Result<()> {
    let source = PathBuf::from(std::env::var("SSMT4_TEST_OVERTONE_DIR")?);
    let data = tempfile::tempdir()?;
    let plan = PackagePlan::overtone(VERSION)?;
    // 真实文件只读使用，破坏性检查限定在本次测试生成的缓存副本。
    let inputs = FILES.iter().map(|name| fs::File::open(source.join(name))).collect::<io::Result<_>>()?;
    publish(&open_existing(data.path())?, &plan, inputs)?;
    assert!(contains_plan(data.path(), &plan)?);
    // 只改最后一个文件的一个字节，验证发布后的离线查询不会遗漏第三个附件。
    let files = cache::downloaded(data.path(), (ID, VERSION), plan.pinned_installer())?;
    let path = files.join(FILES[2]);
    let mut bytes = fs::read(&path)?;
    bytes[0] ^= 1;
    fs::write(&path, bytes)?;
    rejects(cache::list(data.path(), ID), "SHA-256 不匹配")?;
    fs::remove_file(path)?;
    rejects(contains_plan(data.path(), &plan), "缺少 overtone-start.dll")?;
    Ok(())
}
