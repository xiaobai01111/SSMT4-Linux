//! 对真实文件做轮换、重写和超额采样。测试中的 poll 代替定时器，不依赖本机的时间精度。
use super::*;
use std::{io::Write, os::unix::fs::symlink};
const START: &str = "======================\nProton: 1730000000 proton-9.0-4\n";
const END: &str = "======================\n";

// 相对输出路径故意不设置 Prefix，验证只解析工作目录。
fn gst(root: &Path) -> Value {
    json!({"files":{"cwd":root},"env":{"GST_DEBUG_FILE":"gstreamer.log"}})
}

// Proton 的点目录按本次游戏工作目录解释。
fn proton(root: &Path) -> Value {
    json!({"files":{"cwd":root},"windowsArgv":["game.exe"],"env":{"PROTON_LOG":"1","GAMEID":"umu-42","PROTON_LOG_DIR":"."}})
}

// 追加用单独写端，以复现采集器与游戏各自持有文件的情形。
fn append(path: &Path, text: &str) -> io::Result<()> {
    File::options().append(true).open(path)?.write_all(text.as_bytes())
}

#[test]
fn only_reads_complete_appended_lines_of_an_independent_file() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let file = root.join("gstreamer.log");
    let plan = gst(root);
    let mut sink = Sink::default();
    // 启动前的半行不能和本次内容拼接，也不允许用户的原文件被截断。
    fs::write(&file, "old bytes without delimiter")?;
    let mut files = Files::open(&plan, &mut sink);
    // 不同轮次读到的新增行允许拼接，已有半行则不能混入。
    append(&file, "\nnow ")?;
    files.poll(&mut sink);
    assert!(sink.events.is_empty());
    append(&file, "visible\n")?;
    assert_eq!(files.finish(&mut sink), json!({"gstreamer":"collected"}));
    assert_eq!(sink.events[0]["module"], "runtime.gstreamer");
    assert_eq!(sink.events[0]["message"], "now visible");
    assert_eq!(fs::read_to_string(&file)?, "old bytes without delimiter\nnow visible\n");
    assert_eq!(sink.events.len(), 1);
    Ok(())
}

// 同用户的硬链接也不能代表当前组件。
#[test]
fn excludes_both_link_types() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let private = dir.path().join("secret-file");
    let file = dir.path().join("gstreamer.log");
    let mut sink = Sink::default();
    fs::write(&private, "not for diagnostics")?;
    for hard in [false, true] {
        if hard {
            fs::hard_link(&private, &file)?;
        } else {
            symlink(&private, &file)?;
        }
        let files = Files::open(&gst(dir.path()), &mut sink);
        assert_eq!(files.finish(&mut sink), json!({"gstreamer":"unsupportedPath"}));
        fs::remove_file(&file)?;
    }
    assert!(sink.events.is_empty());
    Ok(())
}

#[test]
fn rotation_drains_the_old_descriptor_without_combining_stacks() -> io::Result<()> {
    for unlink in [false, true] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let file = root.join("gstreamer.log");
        let old = root.join("retired.log");
        let mut sink = Sink::default();
        fs::write(&file, "old run\n")?;
        let mut files = Files::open(&gst(root), &mut sink);
        fs::rename(&file, &old)?;
        // 中间一次采样没有看到旧路径，仍要持有文件，直到新路径出现。
        files.poll(&mut sink);
        append(&old, "first append\nBacktrace:\n=>0 0x1111 in old.dll\n")?;
        // 原文件失去最后的目录项，采集器只能借助先前已打开的句柄。
        if unlink {
            fs::remove_file(old)?;
        }
        fs::write(file, "  1 0x2222 in new.dll\n")?;
        assert_eq!(files.finish(&mut sink), json!({"gstreamer":"collected"}));
        let events: Vec<_> = sink.events.iter().map(|e| json!([e["message"], e["stack"]])).collect();
        assert_eq!(
            Value::Array(events),
            json!([["first append", null], ["Backtrace:", "=>0 0x1111 in old.dll"], ["Backtrace:", "  1 0x2222 in new.dll"]])
        );
    }
    Ok(())
}

#[test]
fn protects_the_open_directory_rejects_paths_and_ignores_unrequested_files() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("cwd");
    let old = dir.path().join("retired");
    fs::create_dir(&root)?;
    let mut sink = Sink::default();
    let mut plan = gst(&root);
    // 错误文件名和无效游戏号都不能导致猜测相邻文件名。
    plan["env"]["VKD3D_LOG_FILE"] = "privatefile".into();
    plan["env"]["PROTON_LOG"] = "1".into();
    plan["env"]["GAMEID"] = "umu-12345678901".into();
    let files = Files::open(&plan, &mut sink);
    // 新旧目录各有同名文件，只接受最初授权的那个目录。
    fs::rename(&root, &old)?;
    fs::create_dir(&root)?;
    fs::write(root.join("gstreamer.log"), "private\n")?;
    fs::write(old.join("gstreamer.log"), "original\n")?;
    assert_eq!(files.finish(&mut sink), json!({"gstreamer":"collected","proton":"unsupportedPath","vkd3d":"unsupportedPath"}));
    assert_eq!(sink.events.len(), 1);
    assert_eq!(sink.events[0]["message"], "original");
    Ok(())
}

// 日志开关关闭时，已有聚合文件不能影响结果。
#[test]
fn disabled_proton_does_not_observe_existing_files() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut sink = Sink::default();
    fs::write(root.join("steam-default.log"), START)?;
    let disabled = json!({"files":{"cwd":root,"prefix":root},"env":{"GAMEID":"umu-default","PROTON_LOG":"0"}});
    let files = Files::open(&disabled, &mut sink);
    assert_eq!(files.finish(&mut sink), json!({}));
    assert!(sink.events.is_empty());
    Ok(())
}

fn body(sink: &Sink) -> Vec<&str> {
    // 非自报行保留在原生输出，不能被比较逻辑吞掉。
    sink.events.iter().filter(|e| e["module"] == "application.native").map(|e| e["message"].as_str().unwrap()).collect()
}

#[test]
fn same_inode_rewrite_requires_observed_zero_before_a_new_header() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("steam-42.log");
    let mut plan = proton(root);
    plan["env"]["GST_DEBUG_FILE"] = "gstreamer.log".into();
    // 同一 inode 在两轮之间覆盖增长，长度增加不足以证明是追加。
    let mut ambiguous = Sink::default();
    fs::write(&path, "old run\n")?;
    let mut files = Files::open(&plan, &mut ambiguous);
    fs::write(&path, format!("{START}Command: ['game.exe']\n{END}must not import\n"))?;
    files.poll(&mut ambiguous);
    assert!(ambiguous.events.is_empty());
    // 无法定位的旧边界后续可以正常追加，但不能抹去已发生的缺口。
    append(&path, "Proton: new output\n")?;
    assert_eq!(files.finish(&mut ambiguous), json!({"proton":"generationUnknown","gstreamer":"notGenerated"}));
    assert_eq!(ambiguous.events.len(), 1);
    assert_eq!(ambiguous.events[0]["message"], "Proton: new output");
    // 单独启动一轮采集，重置权限边界和缺口记录。
    let mut fresh = Sink::default();
    let mut files = Files::open(&plan, &mut fresh);
    fs::write(&path, [])?;
    fs::write(root.join("gstreamer.log"), "sample completed\n")?;
    files.poll(&mut fresh);
    // 同一个 inode 已经观察到归零。正文中的第二个 Command 不能修复头部的无效值。
    fs::write(
        path,
        format!(
            "{START}Command: ['unterminated]\n{END}Command: ['game.exe']\nEffective WINEDEBUG: fixture-outside-header\nProton: Warning: real output\n"
        ),
    )?;
    assert_eq!(files.finish(&mut fresh), json!({"proton":"collected","gstreamer":"collected"}));
    assert!(fresh.events.iter().any(|e| e["module"] == "runtime.gstreamer" && e["message"] == "sample completed"));
    assert!(fresh.events.iter().any(|e| e["level"] == "WARN" && e["message"] == "Proton: Warning: real output"));
    // 后续正文不应追加第二个命令比对事件。
    let commands: Vec<_> = fresh.events.iter().filter(|e| e["fields"]["item"] == "command").collect();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0]["fields"]["comparison"], "unknown");
    assert_eq!(commands[0]["cause"], "Command: ['unterminated]");
    assert_eq!(body(&fresh), [END.trim(), END.trim(), "Command: ['game.exe']", "Effective WINEDEBUG: fixture-outside-header"]);
    Ok(())
}

#[test]
fn proton_end_of_file_is_not_a_complete_header_line() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    for id in ["default", "42"] {
        let mut plan = proton(dir.path());
        // 默认游戏号和数字 ID 均能解析，未指定日志目录时使用启动时锁定的 Prefix。
        plan["env"]["GAMEID"] = json!(format!("umu-{id}"));
        plan["env"]["PROTON_LOG_DIR"] = Value::Null;
        plan["files"]["prefix"] = json!(dir.path());
        let mut sink = Sink::default();
        plan["env"]["WINEDEBUG"] = "token=fixture-eof".into();
        let files = Files::open(&plan, &mut sink);
        let message = "Effective WINEDEBUG: token=fixture-eof";
        fs::write(dir.path().join(format!("steam-{id}.log")), format!("{START}{message}"))?;
        assert_eq!(files.finish(&mut sink), json!({"proton":"collected"}));
        // EOF 的不完整自报可以展示原文，不足以证明设置一致。
        assert_eq!(
            sink.events.last().unwrap(),
            &json!({"module":"runtime.proton.launch","event":"proton_report","level":"INFO",
        "message":"Proton 启动自报：WINEDEBUG unknown","cause":message,"fields":{"item":"WINEDEBUG","comparison":"unknown"}})
        );
    }
    Ok(())
}

#[test]
fn first_sample_keeps_proton_header_and_tail_within_one_budget() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let external = tempfile::tempdir()?;
    // 同样的文件名在允许的两个目录之外仍不可读。
    let outside = external.path().join("gstreamer.log");
    fs::write(&outside, "outside private file\n")?;
    let mut plan = proton(dir.path());
    plan["env"]["WINEDEBUG"] = "fixture-wine-debug".into();
    plan["env"]["WINEDLLOVERRIDES"] = "other-value".into();
    plan["env"]["VKD3D_LOG_FILE"] = "vkd3d.log".into();
    plan["env"]["GST_DEBUG_FILE"] = json!(outside);
    // 使用 Python repr 的真实转义，包括空参数、引号、换行和 Unicode 字符。
    plan["windowsArgv"] = json!([r"Z:\game path\launcher.exe", "", "quote' \" slash\\ line\n😀", "--token=fixture-command-value"]);
    let command = r#"['Z:\\game path\\launcher.exe', "", 'quote\' " slash\\ line\n\U0001f600', '--token=fixture-command-value']"#;
    let mut sink = Sink::default();
    let files = Files::open(&plan, &mut sink);
    let mut log = format!("{START}SteamGameId: 42\nCommand: {command}\nOptions: unused-option\nCommand: ['ignored-duplicate.exe']\n");
    log.push_str("Effective WINEDEBUG: fixture-wine-debug\nEffective WINEDEBUG: ignored-duplicate-debug\n");
    log.push_str(&format!("Effective WINEDLLOVERRIDES: fixture-dll-override\n{END}info:  DXVK: v3.1.1\n"));
    // 用超过总预算的一行将日志头和最后的错误分隔开。
    log.push_str(&"x".repeat(96 * 1024));
    log.push_str("\nProton: Error: late failure\n");
    fs::write(dir.path().join("steam-42.log"), log)?;
    assert_eq!(files.finish(&mut sink), json!({"proton":"collected","vkd3d":"notGenerated","gstreamer":"unsupportedPath"}));
    // 只核对首个自报字段，重复字段保留为普通输出。
    let reports: Vec<_> =
        sink.events.iter().filter(|e| e["event"] == "proton_report").map(|e| json!([e["message"], e["cause"], e["fields"]])).collect();
    assert_eq!(
        Value::Array(reports),
        json!([
            ["Proton: 1730000000 proton-9.0-4",null,{"item":"build","reportedBuild":"1730000000 proton-9.0-4"}],
            ["Proton 启动自报：command match",format!("Command: {command}"),{"item":"command","comparison":"match"}],
            ["Proton 启动自报：WINEDEBUG match","Effective WINEDEBUG: fixture-wine-debug",{"item":"WINEDEBUG","comparison":"match"}],
            ["Proton 启动自报：WINEDLLOVERRIDES different","Effective WINEDLLOVERRIDES: fixture-dll-override",{"item":"WINEDLLOVERRIDES","comparison":"different"}]
        ])
    );
    verify_overflow(&sink);
    Ok(())
}

fn verify_overflow(sink: &Sink) {
    // 重复或未识别的头部行仍显示原文。任意字节缺口不能算作已知数量的丢弃记录。
    assert_eq!(
        body(sink),
        [
            END.trim(),
            "SteamGameId: 42",
            "Options: unused-option",
            "Command: ['ignored-duplicate.exe']",
            "Effective WINEDEBUG: ignored-duplicate-debug",
            END.trim()
        ]
    );
    assert!(sink.events.iter().any(|e| e["fields"]["reportedVersion"] == "3.1.1" && e["fields"]["stream"] == "runtime.proton"));
    assert!(
        sink.events
            .iter()
            .any(|e| e["module"] == "runtime.proton" && e["level"] == "ERROR" && e["message"] == "Proton: Error: late failure")
    );
    // 路径拒绝或跳过中间区间均标记缺口。
    assert!(sink.incomplete);
    assert_eq!(sink.discarded, 0);
    assert!(sink.events.iter().all(|e| !e["message"].as_str().unwrap().contains("outside private file")));
}
