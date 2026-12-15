//! 在隔离的 HOME 中验证真实下载设置助手的规则与写入行为。

use super::{plan, reply, run, sample};
use serde::Deserialize;
use serde_json::Value;
use std::{fs, io, path::Path};

const CMD: &str = "ui-download-config";

// 配置计数均可用 u16 表示；测试使用有符号整数生成上下界外的相邻值。
fn bound(ranges: &Value, field: &str, edge: &str) -> io::Result<i64> {
    Ok(i64::deserialize(&ranges[field][edge])?)
}

// 每次拒绝后检查整个配置原件，不只检查回执中报错的字段。
fn check_rejections(home: &Path, ranges: &Value, mut args: [&str; 7]) -> io::Result<()> {
    let file = home.join(".SSMT4-Linux/config/global.conf");
    let before = fs::read_to_string(&file)?;
    // 主题由其他助手写入，拒绝非法限额时不能影响这一字段。
    let fields = super::config_document::parse(&before)?;
    assert_eq!(fields["theme"].as_str(), Some("light"));
    let max_rate = args[5].parse::<u128>().map_err(io::Error::other)?;
    let connections = args[3].parse::<i64>().map_err(io::Error::other)?;
    // 同时提交一个有效改动，以便发现助手是否在拒绝前已经部分落盘。
    args[5] = "0";
    let reject = |index: usize, value: &str| -> io::Result<()> {
        let mut invalid = args;
        invalid[index] = value;
        assert!(!run(home, &invalid)?.status.success(), "{invalid:?}");
        assert_eq!(fs::read_to_string(&file)?, before);
        Ok(())
    };
    for (index, field) in [(2, "activeTasks"), (3, "connections"), (4, "perFile"), (6, "networkTimeoutSeconds")] {
        reject(index, &(bound(ranges, field, "min")? - 1).to_string())?;
        reject(index, &(bound(ranges, field, "max")? + 1).to_string())?;
    }
    // 分别覆盖任务与连接的跨字段约束，以及带宽的位宽和十进制语法。
    reject(2, &(connections + 1).to_string())?;
    reject(5, &(max_rate + 1).to_string())?;
    reject(5, "+9")
}

/// 设置助手不能提前激活待迁移的目录，校验失败也不能部分写回旧配置。
#[test]
fn download_limits_commit_together_in_active_config() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let home = home.path();
    reply(home, &["ui-preferences", "theme", "light"])?;
    let next = home.join("下次配置");
    fs::create_dir(&next)?;
    plan(home, "config", &next)?;
    let rules: Value = toml::from_str(include_str!("../../../src/shared/limits.toml")).map_err(io::Error::other)?;
    let ranges = &rules["ranges"];
    let bandwidth = &rules["globalBytesPerSecond"];
    let max = bandwidth["max"].as_str().ok_or_else(|| io::Error::other("带宽上限必须是十进制字符串"))?;
    let tasks = bound(ranges, "activeTasks", "min")?;
    let connections = bound(ranges, "connections", "min")?.max(tasks);
    let per_file = bound(ranges, "perFile", "max")?;
    let min_timeout = bound(ranges, "networkTimeoutSeconds", "min")?;
    let max_timeout = bound(ranges, "networkTimeoutSeconds", "max")?;
    // 升级前的配置没有超时键；首次读取不能要求用户先重存配置。
    let defaults = reply(home, &[CMD])?;
    for field in ["activeTasks", "connections", "perFile", "networkTimeoutSeconds"] {
        assert_eq!(defaults[field], ranges[field]["default"]);
    }
    assert_eq!(defaults["globalBytesPerSecond"], bandwidth["default"]);
    let min_time = min_timeout.to_string();
    let max_time = max_timeout.to_string();
    let mut args = [CMD, "set", &tasks.to_string(), &connections.to_string(), &per_file.to_string(), max, &min_time];
    assert_eq!(reply(home, &args)?["networkTimeoutSeconds"], min_timeout);
    args[6] = &max_time;
    let stored = reply(home, &args)?;
    assert_eq!(stored["networkTimeoutSeconds"], max_timeout);
    assert_eq!(stored["activeTasks"], tasks);
    assert_eq!(stored["connections"], connections);
    // 单文件上限可以大于全局连接数；实际派发仍只取剩余名额。
    assert_eq!(stored["perFile"], per_file);
    assert_eq!(stored["globalBytesPerSecond"].as_str(), Some(max));
    // 下限与已存上限不同，确保非法带宽也不会触发部分更新。
    args[6] = &min_time;
    check_rejections(home, ranges, args)?;
    assert_eq!(reply(home, &[CMD])?, stored);
    assert!(!next.join("global.conf").exists());
    // 绕过助手直接修改原生配置时，读取仍须拒绝越界值。
    let file = home.join(".SSMT4-Linux/config/global.conf");
    let before = fs::read_to_string(&file)?;
    let invalid = before.replace(
        &format!("download_network_timeout_seconds = \"{max_timeout}\""),
        &format!("download_network_timeout_seconds = \"{}\"", max_timeout + 1),
    );
    assert_ne!(invalid, before);
    sample(&file, &invalid)?;
    assert!(!run(home, &[CMD])?.status.success());
    assert_eq!(fs::read_to_string(&file)?, invalid);
    Ok(())
}

#[test]
fn download_proxy_choice_is_atomic_and_never_copies_the_environment() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    assert_eq!(reply(home, &[CMD])?["proxy"], "system");
    let mut args = [CMD, "set", "2", "12", "3", "0", "30", "http://[::1]:8080"];
    let custom = reply(home, &args)?;
    assert_eq!(custom["proxy"], args[7]);
    // 未提供代理字段的旧客户端只保存限额。
    assert_eq!(reply(home, &args[..7])?, custom);
    for invalid in [
        "http://user:secret@proxy.invalid",
        "socks5://localhost",
        "https://proxy/path",
        "http://a:65536",
        "http://a?token=secret",
        "direct\n",
    ] {
        args[2] = "1";
        args[7] = invalid;
        let result = run(home, &args)?;
        assert!(!result.status.success(), "{invalid}");
        assert!(!String::from_utf8_lossy(&result.stderr).contains("secret"));
        assert_eq!(reply(home, &[CMD])?, custom);
    }
    for choice in ["direct", "https://proxy.invalid:443", "system"] {
        args[7] = choice;
        assert_eq!(reply(home, &args)?["proxy"], choice);
        assert_eq!(reply(home, &[CMD])?["proxy"], choice);
    }
    Ok(())
}
