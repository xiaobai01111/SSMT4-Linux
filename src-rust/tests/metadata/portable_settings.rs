//! 可携带包验证与目标写授权分离；只恢复受支持的首页字段。
use super::{Home, Result, Value, json, move_fixture, read_fixture, write_fixture};
use anyhow::Context;
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
};

const EXPORT: &[&str] = &["ui-metadata", "portable-export"];
const INSPECT: &[&str] = &["ui-metadata", "portable-inspect"];
const PREVIEW: &[&str] = &["ui-metadata", "portable-preview"];
const RESTORE: &[&str] = &["ui-metadata", "portable-restore"];
const APPLY: &[&str] = &["ui-metadata", "apply"];
const HOME: &[&str] = &["ui-preferences", "home-games"];

fn setup() -> Result<(Home, Value)> {
    let source = Home::new()?;
    // 首次无首页字段的正常启动仍不允许签发空包。
    source.ok(&[], None)?;
    assert!(!source.run(EXPORT, None)?.status.success());
    source.json(&["ui-preferences", "home-games", "select", "alpha"])?;
    source.json(&["ui-preferences", "home-games", "select", "beta"])?;
    let committed = fs::read_to_string(source.conf())?;
    // 存盘未确认的编辑不能进入从可信投影导出的包。
    let changed = super::edit(&committed, "home_game_selected", ("beta", "alpha"))
        + "api_token = \"source-fixture-token\"\nresource_path = \"/unrelated/source\"\n";
    write_fixture(source.conf(), changed)?;
    let backup = source.json(EXPORT)?;
    Ok((source, backup))
}

fn response(home: &Home, args: &[&str], request: &Value) -> Result<Value> {
    // 通过真实窄命令响应；不直接调用解析或发布内部实现。
    Ok(serde_json::from_slice(&home.ok(args, Some(request))?.stdout)?)
}

#[test]
fn rescue_verifies_without_either_database_and_restores_on_a_clean_installation() -> Result {
    let (source, backup) = setup()?;
    let text = backup["packageText"].as_str().context("missing backup")?;
    let code = backup["recoveryCode"].as_str().context("missing recovery code")?;
    let package: Value = toml::from_str(text)?;
    assert_eq!(package["fields"], json!({"home_game_ids": "alpha beta", "home_game_selected": "beta"}));
    // 包文档只包含确认的来源字段，独立恢复码也不能内嵌。
    for excluded in ["source-fixture-token", "/unrelated/source", code] {
        assert!(!text.contains(excluded));
    }

    let fixed = source.metadata().join("index.sqlite3");
    let business = source.root().join("config/ssmt4.sqlite3");
    assert!(fixed.is_file() && business.is_file());
    // 两个库都损坏仍可检验包的原文，但不能对这台机器签发写授权。
    write_fixture(&fixed, b"damaged recovery index")?;
    write_fixture(&business, b"damaged business database")?;
    let source_conf = read_fixture(source.conf())?;
    let viewed = response(&source, INSPECT, &backup)?;
    assert_eq!(viewed["homeGameIds"], json!(["alpha", "beta"]));
    assert_eq!(viewed["homeGameSelected"], "beta");
    assert_eq!(response(&source, PREVIEW, &backup)?["previewToken"], Value::Null);

    // 空 HOME 能进行只读检查而不预建库；只有明确初始化后才可预览覆盖。
    let target = Home::new()?;
    assert_eq!(response(&target, INSPECT, &backup)?, viewed);
    assert!(!target.root().exists());
    target.ok(&[], None)?;
    target.json(&["ui-preferences", "language", "en"])?;
    let text = fs::read_to_string(target.conf())? + "api_token = \"target-fixture-token\"\nresource_path = \"/unrelated/target\"\n";
    write_fixture(target.conf(), text.as_bytes())?;
    let original = fs::metadata(target.conf())?;
    let preview = response(&target, PREVIEW, &backup)?;
    assert_eq!(preview["currentHomeGameIds"], json!([]));
    let mut request = backup;
    request["previewToken"] = preview["previewToken"].clone();
    // 授权只对目标档案有效，同一包不能凭该令牌在源机回写。
    assert!(!source.run(RESTORE, Some(&request))?.status.success());
    assert_eq!(read_fixture(&fixed)?, b"damaged recovery index");
    assert_eq!(read_fixture(&business)?, b"damaged business database");
    assert_eq!(read_fixture(source.conf())?, source_conf);

    response(&target, RESTORE, &request)?;
    // 排队回执不是发布回执，重启前活动字节不能变动。
    assert_eq!(read_fixture(target.conf())?, text.as_bytes());
    let queued = target.json(&["ui-metadata", "status"])?;
    assert_eq!(queued["planProgress"]["items"][0]["source"], "portable");
    assert_eq!(queued["planProgress"]["phase"], "queued");
    target.ok(&[], None)?;
    let settled = target.json(&["ui-metadata", "status"])?;
    let actual = target.json(HOME)?;
    // 用真实业务读回及最终回执共同证明发布结果。
    assert_eq!(actual["ids"], viewed["homeGameIds"]);
    assert_eq!(actual["selected"], "beta");
    let progress = &settled["planProgress"];
    assert_eq!(progress["phase"], "settled");
    assert_eq!(progress["items"][0]["source"], "portable");
    assert_eq!(progress["items"][0]["verified"], true);
    let published = super::config_document::parse(&fs::read_to_string(target.conf())?)?;
    // 私有字段与目的机资源位置不是可移植投影，发布后保留目的机的值。
    assert_eq!(published["api_token"].as_str(), Some("target-fixture-token"));
    assert_eq!(published["language"].as_str(), Some("en"));
    assert_eq!(published["resource_path"].as_str(), Some("/unrelated/target"));
    let originals = fs::read_dir(target.root().join("config"))?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(".ssmt4-recovery-"))
        .map(|entry| entry.path().join("global.conf"))
        .collect::<Vec<_>>();
    // 原件以 inode 与全部字节共同证明，不是只有相同内容的临时拷贝。
    assert_eq!(originals.len(), 1);
    assert_eq!(fs::metadata(&originals[0])?.ino(), original.ino());
    assert_eq!(read_fixture(&originals[0])?, text.as_bytes());
    assert_eq!(response(&target, PREVIEW, &request_without_token(request))?["previewToken"], Value::Null);
    Ok(())
}

#[test]
fn signed_v1_json_still_restores_but_confirmation_binds_the_original_bytes() -> Result {
    // 固定旧版字节和独立恢复码，避免新导出和新校验同时改变签名协议而未被发现。
    let code = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    let legacy = concat!(
        r#"{"format":"ssmt4-home-selection","formatVersion":1,"sourceId":"749f986a4f154d81aa68a48b3eaa57f5","#,
        r#""fields":{"home_game_ids":"alpha beta","home_game_selected":"beta"},"#,
        r#""proof":"f6282e65a02c4a05b60bcaf94e8448f632d953706485e50201268f0d9de8b466"}"#,
    );
    let same_selection = r#"format = "ssmt4-home-selection"
formatVersion = 1
sourceId = "749f986a4f154d81aa68a48b3eaa57f5"
proof = "f6282e65a02c4a05b60bcaf94e8448f632d953706485e50201268f0d9de8b466"

[fields]
home_game_ids = "alpha beta"
home_game_selected = "beta"
"#;
    let target = Home::new()?;
    let mut request = json!({"packageText":legacy,"recoveryCode":code});
    let mut other = json!({"packageText":same_selection,"recoveryCode":code});
    assert_eq!(response(&target, INSPECT, &request)?, response(&target, INSPECT, &other)?);
    // 旧版仍拒绝附加空白和字段修改。
    for text in [format!("{legacy}\n"), legacy.replace("alpha beta", "gamma beta")] {
        assert!(!target.run(INSPECT, Some(&json!({"packageText":text,"recoveryCode":code})))?.status.success());
    }
    target.ok(&[], None)?;
    let preview = response(&target, PREVIEW, &request)?;
    request["previewToken"] = preview["previewToken"].clone();
    other["previewToken"] = preview["previewToken"].clone();
    // 两种表示的签名和业务值一致，替换原文仍须重新预览。
    assert!(!target.run(RESTORE, Some(&other))?.status.success());
    response(&target, RESTORE, &request)?;
    target.ok(&[], None)?;
    let games = target.json(HOME)?;
    assert_eq!(games["ids"], json!(["alpha", "beta"]));
    assert_eq!(games["selected"], "beta");
    Ok(())
}

#[test]
fn invalid_or_unauthenticated_packages_never_enter_the_recovery_plan() -> Result {
    let (source, backup) = setup()?;
    let text = backup["packageText"].as_str().context("missing backup")?;
    let code = backup["recoveryCode"].as_str().context("missing recovery code")?;
    let altered_code = format!("{}{}", if code.starts_with('a') { 'b' } else { 'a' }, &code[1..]);
    // 分别覆盖身份、文档结构、支持范围、规范原文和输入大小。
    let rejects = [
        json!({"packageText": text, "recoveryCode": altered_code}),
        json!({"packageText": text}),
        json!({"packageText": text, "recoveryCode": code, "path": "/unmanaged"}),
        json!({"packageText": text.replace("formatVersion = 1", "formatVersion = 2"), "recoveryCode": code}),
        json!({"packageText": text.replace("ssmt4-home-selection", "other-selection"), "recoveryCode": code}),
        json!({"packageText": text.replace("sourceId =", "unknownSource ="), "recoveryCode": code}),
        json!({"packageText": text.replace("[fields]", "[fields]\napi_token = \"unrelated\""), "recoveryCode": code}),
        json!({"packageText": format!("{text}home_game_selected = \"beta\"\n"), "recoveryCode": code}),
        json!({"packageText": format!("{text}# hidden\n"), "recoveryCode": code}),
        json!({"packageText": text.replace("alpha beta", "alpha alpha"), "recoveryCode": code}),
        json!({"packageText": text.replace("alpha beta", ""), "recoveryCode": code}),
        json!({"packageText": text.replace("home_game_selected = \"beta\"", "home_game_selected = \"unlisted\""), "recoveryCode": code}),
        json!({"packageText": text.replace("alpha beta", "alpha beta gamma"), "recoveryCode": code}),
        json!({"packageText": format!("{text}\n"), "recoveryCode": code}),
        json!({"packageText": " ".repeat(16 * 1024 + 1), "recoveryCode": code}),
    ];
    let current = read_fixture(source.conf())?;
    // 不回显恢复码，也不借无效输入开启排队写入。
    for request in rejects {
        let rejected = source.run(INSPECT, Some(&request))?;
        assert!(!rejected.status.success() && rejected.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&rejected.stderr).contains(code));
    }
    assert_eq!(read_fixture(source.conf())?, current);
    assert_eq!(source.json(&["ui-metadata", "status"])?["pending"], false);
    Ok(())
}

fn request_without_token(mut request: Value) -> Value {
    let removed = request.as_object_mut().unwrap().remove("previewToken");
    assert!(removed.is_some(), "应丢弃上一次预览的令牌");
    request
}

#[test]
fn restore_confirmation_expires_at_both_writes_and_refuses_a_linked_target() -> Result {
    let (_, mut request) = setup()?;
    let target = Home::new()?;
    target.ok(&[], None)?;
    target.json(&["ui-preferences", "home-games", "select", "local"])?;
    let head = || target.head_versions("config-home-games", "global");
    let before = head()?;
    let preview = response(&target, PREVIEW, &request)?;
    assert_eq!(preview["currentHomeGameIds"], json!(["local"]));
    request["previewToken"] = preview["previewToken"].clone();
    // 加入再删除恢复相同内容，但世代前进，旧确认不能重放。
    target.json(&["ui-preferences", "home-games", "select", "new"])?;
    target.json(&["ui-preferences", "home-games", "remove", "new"])?;
    let newer = head()?;
    assert_eq!(newer.0, before.0);
    assert!(newer.2 > before.2);
    assert!(!target.run(RESTORE, Some(&request))?.status.success());
    assert_eq!(head()?, newer);

    // 改写已排队的目标同样过期，即使变化仅在未导出的私有字段。
    request = request_without_token(request);
    let preview = response(&target, PREVIEW, &request)?;
    request["previewToken"] = preview["previewToken"].clone();
    response(&target, RESTORE, &request)?;
    let mut new_live = read_fixture(target.conf())?;
    new_live.extend_from_slice(b"api_token = \"edited-after-queue\"\n");
    write_fixture(target.conf(), &new_live)?;
    target.reject(APPLY)?;
    assert_eq!(head()?, newer);
    assert_eq!(read_fixture(target.conf())?, new_live);
    target.json(&["ui-metadata", "cancel"])?;

    let outside = target.0.path().join("unmanaged.conf");
    // 同一合法正文移到未管理目录，不允许通过符号链接申请目标写授权。
    move_fixture(target.conf(), &outside)?;
    symlink(&outside, target.conf())?;
    request = request_without_token(request);
    assert_eq!(response(&target, PREVIEW, &request)?["previewToken"], Value::Null);
    assert_eq!(read_fixture(outside)?, new_live);
    Ok(())
}

// 经过真实桌面命令，核对被选择的物理目录、成品权限和屏幕可见的回执。
#[test]
fn desktop_saves_new_files_and_freezes_one_verified_snapshot() -> Result {
    let (source, _) = setup()?;
    let save = ["ui-metadata", "portable-save"];
    let select = ["ui-metadata", "portable-select"];
    let directory = source.0.path().join("backups");
    fs::create_dir(&directory)?;
    let alias = source.0.path().join("alias");
    symlink(&directory, &alias)?;
    assert!(!source.run(&save, Some(&json!({"path":alias})))?.status.success());
    // 同一目录重复导出必须得到两个新文件，不能覆盖历史备份。
    let destination = json!({"path":directory});
    let old = directory.join("ssmt4-settings-123.json");
    write_fixture(&old, "original")?;
    let first = response(&source, &save, &destination)?;
    let second = response(&source, &save, &destination)?;
    assert_ne!(first["value"]["filename"], second["value"]["filename"]);
    assert_eq!(read_fixture(old)?, b"original");
    // 文件中只包含签名正文，恢复码只能在公开回执中单独出现。
    let path = directory.join(first["value"]["filename"].as_str().context("filename")?);
    assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("toml"));
    let code = &first["value"]["recoveryCode"];
    let text = fs::read_to_string(&path)?;
    assert!(!text.contains(code.as_str().context("code")?));
    assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
    let selected = response(&source, &select, &json!({"path":path}))?;
    assert_eq!(selected["ticket"], text);
    // 选取后被改写的文件既不能改变已冻结的候选，也不能在救援通道换得入队权限。
    write_fixture(&path, "changed")?;
    let input = json!({"ticket":text,"id":selected["value"]["id"],"recoveryCode":code});
    let preview = response(&source, &["ui-metadata", "portable-readonly"], &input)?;
    assert_eq!(preview["value"]["homeGameIds"], json!(["alpha", "beta"]));
    assert!(preview["confirmation"].is_null());
    Ok(())
}
