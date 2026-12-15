//! 使用真实资源格式和临时签名做升级回归，不在主仓保存第二份版本表或私钥。

use super::*;
use crate::server::migoto::sources::{parse_sources, validate_sources};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::fs;

fn example() -> io::Result<Vec<u8>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("resource").join(signed_package_path()?);
    let bytes = fs::read(&path);
    bytes.map_err(|err| io::Error::new(err.kind(), format!("读取 {} 失败：{err}", path.display())))
}

// 保留旧客户端读取的基线，现有直接附件测试用它重建历史任务。
pub(crate) fn catalog_fixture<T: serde::de::DeserializeOwned>() -> io::Result<T> {
    let bytes = example()?;
    let policy = trust::configuration()?;
    authenticate(&bytes, policy, &policy.public_key)?;
    toml::from_slice(&bytes).map_err(io::Error::other)
}

// 每个用例独立生成密钥，测试夹具没有可用于正式发布的签名材料。
fn key_pair() -> io::Result<Ed25519KeyPair> {
    let key = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).map_err(|_| invalid("无法生成临时签名密钥"))?;
    Ed25519KeyPair::from_pkcs8(key.as_ref()).map_err(|err| invalid(format!("测试密钥无效：{err}")))
}

fn signed(table: &toml::Table, key: &Ed25519KeyPair) -> io::Result<Vec<u8>> {
    let policy = trust::configuration()?;
    let body = toml::to_string(table).map_err(io::Error::other)?;
    let proof = key.sign(&[policy.signature_domain.as_bytes(), body.as_bytes()].concat());
    Ok([policy.signature_header.as_bytes(), crate::checksum::hex(proof).as_bytes(), b"\n", body.as_bytes()].concat())
}

// 仅由 HTTPS 测试的独立子进程调用。其他测试使用发布公钥。
pub(crate) fn sign_fixture(table: &toml::Table) -> io::Result<Vec<u8>> {
    let key = key_pair()?;
    TEST_KEY.set(key.public_key().as_ref().try_into().unwrap()).expect("夹具进程只设置一次公钥");
    signed(table, &key)
}

#[test]
fn signature_covers_selection_routes_and_history() -> io::Result<()> {
    let bytes = example()?;
    validate_sources(&bytes)?;
    let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
    // 旧清单仍可使用，但不能给新协议去掉签名或换成另一把钥匙。
    let body = text.split_once('\n').unwrap().1;
    assert!(parse_sources(body.as_bytes()).is_err());
    // 只插入空格。即使 TOML 解析结果完全相同，字节变化也必须使签名失效。
    for field in ["release_url", "sha256", "github_releases", "release_selection"] {
        let tampered = text.replacen(field, &format!(" {field}"), 1);
        assert!(verify(tampered.as_bytes()).is_err());
    }
    let table = catalog_fixture()?;
    assert!(verify(&signed(&table, &key_pair()?)?).is_err());
    Ok(())
}

#[test]
fn signed_settings_reject_missing_and_invalid_parameters() -> io::Result<()> {
    let settings: toml::Table = crate::server::filesystem::runtime::release::bundled_policy()?;
    let validate = |table: toml::Table| {
        let document: trust::Document = table.try_into().map_err(io::Error::other)?;
        document.checked()
    };
    // 从真实随包表逐项删除，确保没有字段会退回编译期默认值。
    for key in settings["signed_packages"].as_table().unwrap().keys() {
        let mut incomplete = settings.clone();
        let removed = incomplete["signed_packages"].as_table_mut().unwrap().remove(key);
        assert!(removed.is_some(), "{key}");
        assert!(validate(incomplete).is_err(), "{key}");
    }
    // 声明既要满足 TOML 类型，也要满足原始 Ed25519 消息和发行标签约束。
    for (key, value) in [
        ("public_key", "00".repeat(32).into()),
        ("public_key", "+1".repeat(32).into()),
        ("signature_header", "# missing-terminal-space".into()),
        ("signature_domain", "truncated".into()),
        ("first_signed_version", 3i64.into()),
        ("native_release_tag_prefix", "../untrusted".into()),
    ] {
        let mut invalid = settings.clone();
        invalid["signed_packages"][key] = value;
        assert!(validate(invalid).is_err(), "{key}");
    }
    Ok(())
}

#[test]
fn active_manifest_cannot_replace_trust_or_lower_the_signing_threshold() -> io::Result<()> {
    let mut table: toml::Table = catalog_fixture()?;
    let alternate = key_pair()?;
    // 强校验字段和签名头都独立于版本号，候选自报的钥匙和版本阈值没有效力。
    let mut trust: toml::Table = crate::server::filesystem::runtime::release::bundled_policy()?;
    trust["signed_packages"]["public_key"] = crate::checksum::hex(alternate.public_key()).into();
    trust["signed_packages"]["first_signed_version"] = "999.0.0".into();
    let forged = trust.remove("signed_packages").unwrap();
    table.insert("signed_packages".into(), forged);
    table["version"] = 1i64.into();
    assert!(parse_sources(toml::to_string(&table).map_err(io::Error::other)?.as_bytes()).is_err());
    assert!(parse_sources(&signed(&table, &alternate)?).is_err());
    Ok(())
}

#[test]
fn next_signed_version_keeps_the_original_three_files() -> io::Result<()> {
    let mut table: toml::Table = catalog_fixture()?;
    // 新标签只出现在历史表内，不能依赖兼容映射恰好具有相同版本。
    let original = "26.1211.0";
    let next = "126.1211.0".to_owned();
    let rows = table["overtone_releases"].as_array_mut().unwrap();
    let mut row = rows.iter().find(|row| row["version"].as_str() == Some(original)).unwrap().clone();
    row["version"] = next.clone().into();
    row["release_url"] = row["release_url"].as_str().unwrap().replace(original, &next).into();
    rows.push(row);
    table["release_selection"]["overtone"] = next.clone().into();
    let (policy, selected) = selected_catalog(&table)?;
    // 切换后的下载入口和历史回执分别解析不同版本。
    let active = selected.sources.iter().find_map(|s| s.overtone.as_ref()).unwrap();
    assert_eq!(active.version, next);
    let row = super::super::overtone::find(&policy, original)?;
    assert_eq!(row.members().len(), 3);
    // 对照旧收据的整包指纹。只校验成员数量无法识别同一组文件改名或顺序颠倒。
    let fingerprint = crate::checksum::hex(row.pin()?.sha256);
    assert_eq!(fingerprint, "34cb7fe16050e71c4d84efcb3c84e6995827813b87985490d874c3d761ad77d7");
    assert!(row.url(3).is_err());
    Ok(())
}

// 同一签名可以同时调整编译器与 ReShade，旧的 ZIP 和安装器仍须能用于离线核对。
#[test]
fn independent_direct_selections_preserve_prior_receipts() -> io::Result<()> {
    let mut table: toml::Table = catalog_fixture()?;
    for (name, role, version) in [("overtone_compilers", "compiler", "v123.1.2"), ("reshade_releases", "reshade", "123.2.3")] {
        let releases = table[name].as_array_mut().unwrap();
        let mut next = releases[0].clone();
        next["version"] = version.into();
        releases.push(next);
        table["release_selection"][role] = version.into();
    }
    let (policy, config) = selected_catalog(&table)?;
    let compiler = config.sources.iter().find_map(|source| source.overtone_compiler.as_ref()).unwrap();
    let addon = config.sources.iter().find(|source| source.id == "reshade-addon").unwrap();
    assert_eq!(compiler.version, "v123.1.2");
    assert_eq!(addon.pinned.as_ref().unwrap().version, "123.2.3");
    policy.reshade_pin("6.8.0")?;
    super::super::compiler::find(&policy, "v1.10.2611")?;
    // 即使签名正确，同一标签也不允许存在两个候选附件。
    let pins = table["overtone_compilers"].as_array_mut().unwrap();
    pins.push(pins[0].clone());
    assert!(selected_catalog(&table).is_err());
    Ok(())
}

// 新任务使用新仓库和模板，历史任务仍能匹配旧组合。跨代拼接必须被拒绝。
#[test]
fn signed_route_changes_are_complete_and_keep_history() -> io::Result<()> {
    use super::super::{Archive, origins};
    let mut table: toml::Table = catalog_fixture()?;
    let entries = table["sources"].as_array().unwrap().iter().filter(|item| Archive::for_id(item["id"].as_str().unwrap()).protected());
    let mut rows: Vec<_> = entries.cloned().collect();
    let mut urls = table["github_releases"].clone();
    urls["download_url"] = "https://cdn.example/{repo}/{tag}/{name}".into();
    for entry in &mut rows {
        entry["repo"] = format!("NewOrg/{}", entry["id"].as_str().unwrap()).into();
    }
    let route = toml::Table::from_iter([("github_releases".into(), urls), ("sources".into(), rows.into())]);
    table.insert("release_routes".into(), toml::Value::Array(vec![route.into()]));
    let (policy, config) = selected_catalog(&table)?;
    let bunny = config.sources.iter().find(|entry| entry.id == "projectbunny").unwrap();
    let asset = bunny.assets.as_ref().unwrap().x86_64.as_ref().unwrap();
    let new = config.github_releases.as_ref();
    let old = policy.github_releases.as_ref();
    let original = policy.sources.iter().find(|entry| entry.id == bunny.id).unwrap();
    assert_eq!(bunny.repo, "NewOrg/projectbunny");
    assert!(origins::official_source(&policy, (&bunny.id, &bunny.repo), (asset, new)));
    assert!(origins::official_source(&policy, (&bunny.id, &original.repo), (asset, old)));
    assert!(!origins::official_source(&policy, (&bunny.id, &original.repo), (asset, new)));
    // 缺少其中一个固定仓库时不能把其他仓库切到新模板。
    table["release_routes"][0]["sources"].as_array_mut().unwrap().pop();
    assert!(selected_catalog(&table).is_err());
    Ok(())
}

// 用临时密钥核准下一代资源，执行与更新入口一致的映射和依赖检查。
fn selected_catalog(table: &toml::Table) -> io::Result<(Sources, Sources)> {
    let key = key_pair()?;
    let bytes = signed(table, &key)?;
    authenticate(&bytes, trust::configuration()?, key.public_key().as_ref())?;
    let policy: Sources = toml::from_slice(&bytes).map_err(io::Error::other)?;
    policy.check_history()?;
    let mut selected: Sources = toml::from_slice(&bytes).map_err(io::Error::other)?;
    selected.select(&policy)?;
    super::super::validate_mappings(&selected.sources, (selected.github_releases.as_ref(), &policy))?;
    selected.validate_contract()?;
    Ok((policy, selected))
}
