//! 测试只检查发布元数据与任务日志，不访问 CDN、运行 EXE 或接触玩家数据。

use super::*;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Write,
};

const TARGET: &[u8] = include_bytes!("target.json");

fn selection() -> Choice {
    Choice { channel: String::new(), quality: String::new(), version: "1.0".into() }
}

// 小包仅包含声明数据，计划的游戏目录与文件入口来自不同的字段。
fn checked_plan(value: &Value) -> io::Result<Plan> {
    let bytes = serde_json::to_vec(value)?;
    // 和真实发布入口一样先走约定反序列化，再验证冻结计划。
    let target = catalog::target(&bytes, "fixture", &selection())?;
    let mut plan = Plan {
        required_launcher: None,
        prefix_launcher: None,
        game_id: "fixture".into(),
        folder: "游戏 文件".into(),
        revision: "a".repeat(64),
        channel: target.selection.channel,
        quality: target.selection.quality,
        version: target.selection.version,
        entry: target.entry,
        assets: target.assets,
        install: target.install,
        target_sha256: "b".repeat(64),
        total_size: 0,
    };
    plan.normalize()?;
    Ok(plan)
}

// 每种破坏重新读同一个正常目标，避免测试间继承已改坏的字段。
fn target() -> Value {
    serde_json::from_slice(TARGET).unwrap()
}

#[test]
fn names_follow_windows_semantics_without_renaming() {
    assert!(validate_path("游戏 文件/界面/CursorHi@1.25x.png").is_ok());
    // 点、分隔符、设备别名和 ADS 均不能成为赋予安装器的路径能力。
    for path in [
        "",
        "/abs",
        "a//b",
        "a/",
        "a/./b",
        "a/../b",
        "C:/a",
        "a\\b",
        "a\n",
        "\\\\host\\file",
        "a.",
        "file ",
        "con.txt",
        "NUL .x",
        "LPT¹.log",
        "COM2",
        "a:stream",
        "a*",
        "a|",
    ] {
        assert!(validate_path(path).is_err(), "{path:?}");
    }
    assert!(paths::validate_folder("preFIX").is_err());
    // 折叠后的键只用于拒绝碰撞；不以折叠结果改写真实中文或重音文件名。
    assert_eq!(component_key("Straße"), component_key("STRASSE"));
    assert_eq!(component_key("Café"), component_key("Cafe\u{301}"));
}

#[test]
fn tree_conflicts_and_duplicates_are_distinct() {
    let mut base = checked_plan(&target()).unwrap();
    // 超过 32 位的夹具能发现成员去重时总量被窄化。
    assert_eq!(base.total_size, 4_294_967_297);
    // 相同路径、相同约束可以追加镜像，却不能多记字节或成员序号。
    let mut duplicate = base.assets[0].clone();
    duplicate.urls = vec!["https://backup.example/app".into()];
    base.assets.push(duplicate);
    // 一次规范化后序号稳定，传输窗口可以直接以数组位置引用成员。
    base.normalize().unwrap();
    assert_eq!((base.total_size, base.assets.len(), base.assets[0].urls.len()), (4_294_967_297, 2, 2));
    for path in ["UI", "ui/cursor", "UI/CursorHi@1.25x.png/child", "UI/CURSORHI@1.25X.PNG"] {
        let mut conflict = base.clone();
        // 同步改变入口，确保不是因旧入口缺失而得到错误。
        conflict.assets[0].path = path.into();
        conflict.entry = path.into();
        assert!(conflict.normalize().is_err(), "{path}");
    }
    // 路径相同但长度不同必须拒绝，不能退化成同一文件的镜像。
    let mut different = base.assets[0].clone();
    different.size += 1;
    base.assets.push(different);
    assert!(base.normalize().is_err());
}

#[test]
fn schema_cannot_expand_execution_authority() {
    let mut value = target();
    // 显式标记才授予执行权限；随意增加 setup 或命令字段不能绕过动作白名单。
    for action in [
        json!({"kind":"script","command":"start"}),
        json!({"kind":"files","setup":"run.exe"}),
        json!({"kind":"installer","setup":"missing.exe","entrySha256":"a".repeat(64)}),
        json!({"kind":"archive","format":"zip","parts":[],"root":".","unpackedBytes":0}),
    ] {
        value["install"] = action;
        assert!(checked_plan(&value).is_err());
    }
}

#[test]
fn patcher_pak_requires_exact_media_spans_and_output_tree() {
    let mut value = target();
    value["assets"][1]["size"] = json!(30);
    value["install"] = json!({
        "kind": "patcherpak",
        "unpackedBytes": 12,
        "packs": [{"asset": 1, "members": [
            {"path": "Media/A", "offset": 4, "size": 8, "hash": {"md5": "a".repeat(32)}},
            {"path": "Media/B", "offset": 15, "size": 4, "hash": {"md5": "b".repeat(32)}}
        ]}]
    });
    assert_eq!(checked_plan(&value).unwrap().total_size, 4_294_967_327);
    // 分别破坏编号、偏移、总量和两个产物的路径，再检查同一下载成员不能被两个分包引用。
    for (path, change) in [
        ("/install/packs/0/asset", json!(2)),
        ("/install/packs/0/members/1/offset", json!(11)),
        ("/install/packs/0/members/1/offset", json!(u64::MAX)),
        ("/install/packs/0/members/1/path", json!("media/B")),
        ("/install/packs/0/members/1/path", json!("游戏 文件/Run.exe")),
        ("/install/packs/0/members/1/path", json!("../external")),
        ("/install/unpackedBytes", json!(11)),
    ] {
        let mut bad = value.clone();
        *bad.pointer_mut(path).unwrap() = change;
        assert!(checked_plan(&bad).is_err(), "{path}");
    }
    let repeated = value["install"]["packs"][0].clone();
    value["install"]["packs"].as_array_mut().unwrap().push(repeated);
    assert!(checked_plan(&value).is_err());
}

// 默认项故意使用空渠道和画质，覆盖没有区服概念的独立游戏。
fn index_value() -> Value {
    json!({"schema":2,"type":"game-install","gameId":"fixture","releases":[
        {"selection":selection(),"path":"manifests/releases/default.json","sha256":"a".repeat(64)}
    ]})
}

// 不使用真实文件交付检查；路径和摘要的绑定另有资源来源测试。
fn checked_index(value: &Value) -> io::Result<Vec<catalog::Reference>> {
    catalog::index(&serde_json::to_vec(value)?, "fixture", |path, sha| {
        assert!(path.starts_with("manifests/releases/"));
        assert_eq!(sha, "a".repeat(64));
        Ok(())
    })
}

#[test]
fn index_keys_and_target_paths_are_unique() {
    let value = index_value();
    assert_eq!(checked_index(&value).unwrap()[0].selection, selection());
    // 分开制造选择冲突和引用冲突，两次都保持其他字段有效。
    for (field, replacement) in
        [("path", json!("manifests/releases/other.json")), ("selection", json!({"channel":"cn","quality":"HD","version":"2.0"}))]
    {
        let mut duplicate = value.clone();
        let mut added = duplicate["releases"][0].clone();
        added[field] = replacement;
        duplicate["releases"].as_array_mut().unwrap().push(added);
        assert!(checked_index(&duplicate).is_err(), "{field}");
    }
}

#[test]
fn index_supports_metadata_only_and_rejects_old_or_invalid_metadata() {
    // 空目录合法，但不能把旧版索引误识别为仅供展示的资源包。
    let mut empty = index_value();
    empty["releases"] = json!([]);
    assert!(checked_index(&empty).unwrap().is_empty());
    empty["schema"] = json!(1);
    assert!(checked_index(&empty).err().unwrap().to_string().contains("schema:2 game-install"));
    // 身份、选项键和摘要分别失败，验证错误不会推迟到下载阶段。
    for (pointer, replacement) in [
        ("/gameId", json!("other")),
        ("/releases/0/selection/channel", json!("-bad")),
        ("/releases/0/selection/quality", json!("有空格")),
        ("/releases/0/selection/quality", json!("a".repeat(97))),
        ("/releases/0/selection/version", json!(" 1.0")),
        ("/releases/0/sha256", json!("A".repeat(64))),
    ] {
        let mut value = index_value();
        *value.pointer_mut(pointer).unwrap() = replacement;
        assert!(checked_index(&value).is_err(), "{pointer}");
    }
}

#[test]
fn every_catalog_and_target_object_rejects_unknown_fields() {
    // 子对象也必须拒绝多余字段，否则拼错动作或摘要会被静默丢弃。
    for pointer in ["", "/releases/0", "/releases/0/selection"] {
        let mut value = index_value();
        value.pointer_mut(pointer).unwrap()["extra"] = json!(true);
        assert!(checked_index(&value).is_err(), "{pointer}");
    }
    for pointer in ["", "/selection", "/assets/0", "/assets/0/hash"] {
        let mut value = target();
        value.pointer_mut(pointer).unwrap()["extra"] = json!(true);
        assert!(checked_plan(&value).is_err(), "{pointer}");
    }
}

#[test]
fn addresses_never_authorize_remote_http_or_credentials() {
    // 合法回环保留测试来源；HTTPS 签名查询不是 URL 内用户名或密码。
    for url in ["http://127.0.0.2/x", "http://[::1]:3900/a", "https://example.com/x?k=a"] {
        assert!(validate::source_url(url).is_ok());
    }
    // 禁止 DNS 名称和 WHATWG 解析后才变成回环的缩写/整数主机。
    for url in [
        "https://user:pass@host/x",
        "https://@host/x",
        "file:///etc/passwd",
        "http://localhost/x",
        "http://example.com/x",
        "http://127.1/x",
        "http://2130706433/x",
        "http://[::2]/a",
    ] {
        assert!(validate::source_url(url).is_err(), "{url}");
    }
}

#[test]
fn replay_binds_the_exact_journal_bytes() {
    // 通过真实路径和 FD 检查落盘与恢复，不用序列化内存对象替代日志。
    let dir = tempfile::tempdir().unwrap();
    let task = File::open(dir.path()).unwrap();
    let plan = checked_plan(&target()).unwrap();
    let digest = plan.save(&task).unwrap();
    // 使用保存实际返回的摘要先验证一轮恢复，再改变磁盘字节。
    assert_eq!(Plan::load(&task, &digest).unwrap(), plan);
    // 追加空白不影响 JSON 语义，仍必须使父日志授权失效。
    let file = dir.path().join("plan.json");
    let mut stream = fs::OpenOptions::new().append(true).open(&file).unwrap();
    stream.write_all(b" ").unwrap();
    assert!(Plan::load(&task, &digest).is_err());
}

#[test]
fn installer_prefix_candidate_is_an_exact_relative_executable() {
    let mut value = target();
    value["install"] = json!({"kind":"installer","setup":"游戏 文件/Run.exe","entrySha256":"f".repeat(64),
        "prefixEntry":"Program Files/示例/Start.exe"});
    assert_eq!(checked_plan(&value).unwrap().install.prefix_entry(), Some("Program Files/示例/Start.exe"));
    // 不能把绝对盘符、父目录或非程序文件登记为可验收的位置。
    for invalid in ["C:/Start.exe", "../Start.exe", "Start.dll"] {
        value["install"]["prefixEntry"] = json!(invalid);
        assert!(checked_plan(&value).is_err(), "{invalid}");
    }
}

#[test]
fn media_and_final_entry_have_separate_namespaces() {
    let mut value = target();
    let release = &mut value;
    release["entry"] = json!("bin/installed.exe");
    release["install"] = json!({"kind":"installer","setup":"游戏 文件/Run.exe","entrySha256":"f".repeat(64)});
    // 入口是向导的产物，不要求已经出现在安装介质中。
    assert!(matches!(checked_plan(&value).unwrap().install, Install::Installer { .. }));
    let action = json!({"kind":"archive","format":"7z","parts":["part-02","part-01"],
        "root":"wrapped","unpackedBytes":0,"setup":"media/setup.exe","entrySha256":"b".repeat(64)});
    let release = &mut value;
    release["assets"][0]["path"] = json!("part-01");
    release["assets"][1]["path"] = json!("part-02");
    release["install"] = action;
    // 包内向导不需要与独立卷同名，显式卷序也不按文件名重排。
    let Install::Archive { parts, setup, .. } = checked_plan(&value).unwrap().install else { panic!("必须保留归档动作") };
    assert_eq!(parts, ["part-02", "part-01"]);
    assert_eq!(setup.as_deref(), Some("media/setup.exe"));
    value["install"]["parts"][1] = json!("part-02");
    assert!(checked_plan(&value).is_err());
}

#[test]
fn source_and_total_substitutions_fail_before_dispatch() {
    // 每种破坏都从同一份合法原文开始，确保失败原因不会被其他错误遮蔽。
    for (pointer, replacement) in [
        ("/gameId", json!("wrong-game")),
        ("/selection/channel", json!("other")),
        ("/selection/quality", json!("HD")),
        ("/selection/version", json!("2.0")),
        ("/assets/1/size", json!(u64::MAX)),
        ("/assets/1/path", json!("UI/..")),
    ] {
        let mut value = target();
        *value.pointer_mut(pointer).expect("测试路径应存在") = replacement;
        assert!(checked_plan(&value).is_err(), "{pointer}");
    }
}
