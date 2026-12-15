//! 通过真实编辑入口覆盖稀疏档案、并发保存、模板和未分配状态。
use super::*;
use crate::server::{database::Database, game_launch::profile::stored};

fn request(expected: Value) -> Edit {
    // 故意使用稀疏的原始记录和较全的界面模型，检验补缺省操作没有修改数据库原文。
    let defaults = json!({
        "info":{"displayName":"original"},
        "launch":{"args":"","migotoEnabled":false,"migotoMode":"dx11","env":[]},
        "runtime":{"proton":{"log":false,"language":"system"}}
    });
    Edit { expected, draft: defaults.clone(), defaults, replace: Vec::new() }
}

#[test]
fn requires_explicit_baseline_valid_shape_and_unambiguous_replacement() -> io::Result<()> {
    let model = super::super::editor::template()?;
    let mut body = json!({"draft":model,"replace":[]});
    // 省略基线和显式给出 null 不等价，即使当前文档确实尚未存在。
    let submission = |body: &Value| Edit::read(body.to_string().as_bytes(), model.clone());
    assert!(submission(&body).is_err());
    assert!(submission(&json!([null, model, model, []])).is_err());
    body["expected"] = Value::Null;
    submission(&body)?;
    // 旧版提交即使篡改默认字段，也不能把实际修改伪装成空操作。
    let mut legacy = body.clone();
    legacy["draft"]["launch"]["migotoEnabled"] = json!(true);
    legacy["defaults"] = legacy["draft"].clone();
    let accepted = submission(&legacy)?;
    let created = accepted.create();
    assert_eq!(created, Ok(legacy["draft"].clone()));
    for scope in [json!(["all", "info"]), json!(["launch", "launch"]), json!(["other"])] {
        body["replace"] = scope;
        assert!(submission(&body).is_err());
    }
    body["replace"] = json!(["runtime", "info"]);
    submission(&body)?;
    body["draft"]["launch"]["args"] = json!(false);
    assert!(submission(&body).is_err());
    Ok(())
}

#[test]
fn first_save_and_deleted_or_concurrently_created_records() {
    let mut edit = request(Value::Null);
    assert_eq!(edit.merge(&Value::Null), Ok(Value::Null));
    edit.draft["info"]["displayName"] = json!("new");
    let mut unassigned = edit.draft.clone();
    let removed = unassigned["launch"].as_object_mut().and_then(|fields| fields.remove("migotoMode"));
    assert_eq!(removed, Some(json!("dx11")));
    assert_eq!(edit.merge(&Value::Null), Ok(unassigned));
    // 另一个窗口刚创建了带 Mod 的配置。改名字可以合并，另一个窗口也改了名字则冲突。
    let current = json!({"launch":{"migotoEnabled":true}});
    assert_eq!(edit.merge(&current), Ok(json!({"info":{"displayName":"new"},"launch":{"migotoEnabled":true}})));
    assert_eq!(edit.merge(&json!({"info":{"displayName":"other"}})), Err(Conflict));
    edit.expected = json!({});
    assert_eq!(edit.merge(&Value::Null), Err(Conflict));
}

#[test]
fn equivalent_numeric_representations_do_not_trigger_writes_or_conflicts() {
    // 浏览器重新编码了原始数字，实际保存过的 1.0 与收到的 1 含义一致。
    let mut edit = request(json!({"runtime":{"maxFps":1}}));
    edit.defaults["runtime"]["maxFps"] = json!(0);
    let latest = json!({"runtime":{"maxFps":1.0}});
    edit.draft["runtime"]["maxFps"] = json!(1);
    assert_eq!(edit.merge(&latest), Ok(latest.clone()));
    edit.draft["runtime"]["maxFps"] = json!(2);
    assert_eq!(edit.merge(&latest), Ok(json!({"runtime":{"maxFps":2}})));
    assert!(!equivalent(&json!(9007199254740992_u64), &json!(9007199254740993_u64)));
}

#[test]
fn merges_nested_leaves_preserving_raw_environment_and_concurrent_extensions() {
    let mut edit = request(json!({"launch":{"env":[{"key":"FOO","future":1}]}}));
    edit.draft["launch"]["env"] = json!([{"key":"FOO","value":""}]);
    edit.draft["runtime"]["proton"]["log"] = json!(true);
    let latest = json!({
        "launch":{"env":[{"key":"FOO","future":2}],"args":"--new","migotoEnabled":true,"migotoMode":"dx12"},
        "runtime":{"proton":{"language":"fr","future":true}}, "extension":{"a":3}
    });
    let mut merged = latest.clone();
    merged["runtime"]["proton"]["log"] = json!(true);
    assert_eq!(edit.merge(&latest), Ok(merged));
    // 列表被实际编辑时才整组替换，不能覆盖同一列表里并发写入的隐藏属性。
    edit.draft["launch"]["env"] = json!([]);
    assert_eq!(edit.merge(&latest), Err(Conflict));
}

#[test]
fn preserves_extensions_only_on_unambiguous_environment_rows() {
    let mut edit = request(json!({"launch":{"env":[
        {"key":"A","value":"before","note":1}, {"key":"B","value":"x","note":2},
        {"key":"B","value":"y","note":3}, {"key":"C","value":"z","note":4}, {"key":"C","value":"z","note":5}
    ]}}));
    // A 改值、B 删除其中一行后保留可辨识的那行，C 原有两行完全相同，不能随意套用某一行的备注。
    edit.draft["launch"]["env"] = json!([{"key":"A","value":"after"},{"key":"B","value":"y"},{"key":"C","value":"z"}]);
    let expected = json!({"launch":{"env":[
        {"key":"A","value":"after","note":1},{"key":"B","value":"y","note":3},{"key":"C","value":"z"}
    ]}});
    assert_eq!(edit.merge(&edit.expected), Ok(expected));
}

#[test]
fn explicit_replacements_compare_every_raw_field_in_the_selected_scope() {
    let mut edit = request(json!({"launch":{"future":1},"extension":1}));
    edit.replace.push("launch".into());
    let latest = json!({"launch":{"future":1},"extension":2});
    assert_eq!(edit.merge(&latest), Ok(json!({"launch":edit.draft["launch"],"extension":2})));
    assert_eq!(edit.merge(&json!({"launch":{"future":2}})), Err(Conflict));
    // 根级扩展不在 launch 替换范围内，却在整份导入的冲突校验范围内。
    edit.replace = vec!["all".into()];
    assert_eq!(edit.merge(&latest), Err(Conflict));
    assert_eq!(edit.merge(&edit.expected), Ok(edit.draft.clone()));
    assert_eq!(edit.merge(&edit.draft), Ok(edit.draft.clone()));
}

// 临时目录必须活到数据库断开之后，两个写入测试各自持有独立的连接。
fn database() -> anyhow::Result<(tempfile::TempDir, Database)> {
    let dir = tempfile::tempdir()?;
    let db = Database::open_at(&dir.path().join("test.sqlite3"))?;
    Ok((dir, db))
}

#[test]
fn conflicting_or_converged_edits_do_not_write_any_rows() -> anyhow::Result<()> {
    let (_dir, db) = database()?;
    let conn = db.read_connection()?;
    let latest = json!({"launch":{"args":"--other","migotoEnabled":true}});
    conn.execute("INSERT INTO game_launch_profiles VALUES('demo',?1)", [latest.to_string()])?;
    // 统计整条连接的变更次数，可以发现配置值相同但仍发布了恢复记录的情况。
    let count = conn.total_changes();
    // 同时关闭开关、编辑参数。参数冲突必须在清理部署和任何持久化之前拒绝整单。
    let input = request(json!({"launch":{"migotoEnabled":true}}));
    let mut body = json!({"expected":input.expected,"draft":input.draft,"defaults":input.defaults,"replace":[]});
    // 此库没有对应资源，表单名称使用后端给出的 ID。随请求附带的旧默认名称应当被忽略。
    body["draft"]["info"]["displayName"] = json!("demo");
    body["draft"]["launch"]["args"] = json!("--mine");
    assert_eq!(edit(conn, "demo", body.to_string().as_bytes())?, json!({"conflict":true,"profile":latest}));
    // 只改参数到相同值，不应触发任何写入，哪怕库中原文还缺少若干缺省字段。
    body["draft"]["launch"]["args"] = json!("--other");
    body["draft"]["launch"]["migotoEnabled"] = json!(true);
    assert_eq!(edit(conn, "demo", body.to_string().as_bytes())?, json!({"conflict":false,"profile":latest}));
    assert_eq!(conn.total_changes(), count);
    assert_eq!(stored(conn, "demo")?, Some(latest));
    Ok(())
}

#[test]
fn merged_record_is_bounded_even_when_each_input_fits() -> anyhow::Result<()> {
    let (_dir, db) = database()?;
    let conn = db.read_connection()?;
    // 最新版本增加大型扩展，用户同时保存新封面。两边单独均不超限，合并后必须整单拒绝。
    let half = super::super::LIMIT / 2;
    let latest = json!({"info":{},"future":"x".repeat(half)});
    conn.execute("INSERT INTO game_launch_profiles VALUES('demo',?1)", [latest.to_string()])?;
    let count = conn.total_changes();
    let draft = json!({"info":{"cover":"y".repeat(half)},"launch":{},"runtime":{}});
    let defaults = json!({"info":{"cover":""},"launch":{},"runtime":{}});
    let body = json!({"expected":{},"draft":draft,"defaults":defaults,"replace":[]});
    let error = edit(conn, "demo", body.to_string().as_bytes()).expect_err("合并后的配置超过存储限额");
    assert!(error.to_string().contains("8 MiB"));
    assert_eq!(conn.total_changes(), count);
    Ok(())
}
