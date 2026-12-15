//! 运行声明要能直接投影到宿主结构和既有进程快照，测试不修改安装目录。
use super::decode_declaration;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;

#[derive(Debug, Deserialize, PartialEq)]
struct Sample {
    delay: u32,
    fields: Vec<Value>,
}

#[test]
fn tables_are_unordered_but_lists_and_scalar_types_are_stable() -> io::Result<()> {
    // TOML 表键顺序不能决定默认值。混合选项必须保留整数、小数、布尔和字符串的区别。
    let first = br#"delay = 20
        fields = [0, 0.0, false, "0", { "a.b" = 3, text = "a" }, ["z", "a"]]"#;
    let reversed = br#"fields = [0, 0.0, false, "0", { text = "a", "a.b" = 3 }, ["z", "a"]]
        delay = 20"#;
    let sample = decode_declaration::<Sample>(first)?;
    assert_eq!(sample, decode_declaration::<Sample>(reversed)?);
    assert_eq!(sample.delay, 20);
    // 这些值外观相近，序列化后也必须保持其原本的数字类型。
    assert!(sample.fields[0].is_u64());
    assert!(sample.fields[1].is_f64());
    assert_eq!(json!(sample.fields), json!([0, 0.0, false, "0", {"a.b":3,"text":"a"}, ["z","a"]]));
    Ok(())
}

#[test]
fn repeated_and_unrepresentable_fields_are_rejected_before_projection() {
    // 所有输入都会走同一入口，包括允许自由键的字典，不能靠目标结构碰巧拒绝重复键。
    for bad in [
        "key=1\nkey=2",
        "a.b=1\na={b=2}",
        "[a]\nb=1\n[a]\nc=2",
        "row={item=1, item=2}",
        "constructor=2",
        "nested=[{__proto__=true}]",
        "nested=[{bad=nan}]",
        "nested=[-inf]",
        "created=2020-12-03",
        "value=9223372036854775808",
        r#"{"old":"json"}"#,
    ] {
        assert!(decode_declaration::<Value>(bad.as_bytes()).is_err(), "{bad}");
    }
    // 目标为有界整数时禁止负数、溢出或隐式取整，防止把错误的等待时间写入工作器。
    for delay in ["-1", "1.0", "4294967296", "true", "'42'"] {
        assert!(decode_declaration::<Sample>(format!("delay={delay}\nfields=[]").as_bytes()).is_err(), "{delay}");
    }
}

#[test]
fn index_rejects_ambiguous_names_and_paths_before_selecting_a_module() {
    // 即使目标模块有效，也不应接受同一索引中的路径别名、越界或重复映射。
    for tail in [
        "next='games/settings.toml'",
        "next='Games/Settings.toml'",
        "DEMO='other/file.toml'",
        "demo='other/file.toml'",
        "next='flat.toml'",
        "next='games/../escape.toml'",
        "next='/absolute/escape.toml'",
        "next='games//a.toml'",
        "next='games/./a.toml'",
        "next='games/a.json'",
        r"next='games\escape.toml'",
        "next=1",
        "constructor='games/file.toml'",
        "[other]",
    ] {
        let input = format!("[modules]\ndemo='games/settings.toml'\n{tail}");
        let result = decode_declaration::<super::Index>(input.as_bytes()).and_then(|index| index.resolve("demo").map(str::to_owned));
        assert!(result.is_err(), "{tail}");
    }
}

#[test]
fn only_indexed_files_inside_the_pinned_tree_are_read() -> io::Result<()> {
    use std::{fs, os::unix::fs::symlink};
    let temp = tempfile::tempdir()?;
    let path = temp.path();
    // 每次重开根目录，模拟独立请求之间资源已被替换。
    let lookup = |key| {
        let tree = super::Declarations { root: super::open_existing(path)?, installed: true };
        tree.document::<Value>(key)
    };
    // 平铺的同名文件即便有效，也不能充当缺失索引或文件的回退来源。
    fs::write(path.join("demo.toml"), "enabled=false")?;
    assert!(lookup("demo").is_err());
    fs::write(path.join("sources.toml"), "[modules]\ndemo='games/runtime/model.toml'")?;
    fs::create_dir_all(path.join("games/runtime"))?;
    assert!(lookup("demo").is_err());
    let file = path.join("games/runtime/model.toml");
    fs::write(&file, "enabled=true")?;
    assert_eq!(lookup("demo")?, json!({ "enabled": true }));
    assert!(lookup("missing").is_err());
    // 可写挂载内的链接即便仍在树内也必须拒绝。
    fs::rename(&file, path.join("original"))?;
    symlink(path.join("original"), &file)?;
    assert!(lookup("demo").is_err());
    fs::remove_file(&file)?;
    fs::hard_link(path.join("original"), &file)?;
    assert!(lookup("demo").is_err());
    // 清掉硬链接后恢复独立文件，再单独验证父目录链接。
    fs::remove_file(path.join("original"))?;
    fs::rename(path.join("games"), path.join("moved"))?;
    symlink(path.join("moved"), path.join("games"))?;
    assert!(lookup("demo").is_err());
    Ok(())
}

#[test]
fn read_only_permissions_do_not_make_a_shared_index_trusted() -> io::Result<()> {
    use super::{Declarations, LIMIT, open_existing, read_bytes};
    use std::{fs, os::unix::fs::PermissionsExt};
    let temp = tempfile::tempdir()?;
    let path = temp.path();
    let index = path.join("sources.toml");
    let declaration = b"[modules]\ndemo='games/model.toml'";
    fs::write(&index, declaration)?;
    // 0444 只限制当前文件，所在目录仍能增加或替换条目。
    fs::set_permissions(&index, fs::Permissions::from_mode(0o444))?;
    let root = open_existing(path)?;
    // 普通文件可读；仅增加一个硬链接，三种读取路径都必须拒绝。
    assert_eq!(read_bytes(&root, "sources.toml", LIMIT)?, declaration);
    fs::hard_link(&index, path.join("alias"))?;
    assert!(read_bytes(&root, "sources.toml", LIMIT).is_err());
    for installed in [false, true] {
        let tree = Declarations { root: root.try_clone()?, installed };
        let error = tree.read_path("sources.toml", LIMIT).unwrap_err();
        // 失败必须来自文件归属检查，不能把解码失败当作拒绝链接。
        assert!(error.get_ref().is_some_and(|cause| cause.is::<crate::server::filesystem::RecordNotRegular>()));
    }
    Ok(())
}
