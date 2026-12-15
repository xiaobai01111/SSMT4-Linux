//! 用真实文档生成受控的现场编辑，核对数据恢复后的发布格式。
use super::{Home, Result, Value};
use anyhow::Context;

pub(super) fn home_games(report: &Value) -> &Value {
    // 同一配置可能展示可信头与旧备份；检查对象固定为可信头。
    report["items"]
        .as_array()
        .expect("校验报告应包含条目数组")
        .iter()
        .find(|value| value["kind"] == "config-home-games" && value["source"] == "trusted")
        .expect("首页游戏的可信关联")
}

// 以现场格式仅编辑一个已知字段，保持其余字节和用户手工编辑场景一致。
pub(super) fn edit(text: &str, field: &str, (before, after): (&str, &str)) -> String {
    let line = |value: &str| {
        if text.starts_with("version=2\n") { format!("{field}={value}\n") } else { format!("{field} = \"{value}\"\n") }
    };
    let old = line(before);
    assert_eq!(text.matches(&old).count(), 1, "没有唯一的测试字段 {field}");
    text.replace(&old, &line(after))
}

// 同时替换单游戏列表和选中项，避免只改一项后被业务层回退。
pub(super) fn replace_first_game(text: &str, next: &str) -> String {
    let edited = edit(text, "home_game_ids", ("first", next));
    edit(&edited, "home_game_selected", ("first", next))
}

pub(super) fn published_text(expected: &str) -> Result<String> {
    // 夹具里的旧游戏键已按写出顺序排列，不改变其他字段的顺序或值。
    let Some(fields) = expected.strip_prefix("version=2\n") else { return Ok(expected.to_owned()) };
    let mut published = String::from("version = 3\n");
    for line in fields.lines() {
        let (key, value) = line.split_once('=').context("旧版游戏夹具缺少等号")?;
        published.push_str(&format!("{key} = \"{value}\"\n"));
    }
    Ok(published)
}

// 确认文件已落盘，不能只依赖失败或成功进程返回的业务状态。
pub(super) fn selected_on_disk(h: &Home, expected: &str) -> Result<String> {
    let text = std::fs::read_to_string(h.conf())?;
    let fields = crate::config_document::parse(&text)?;
    assert_eq!(fields["home_game_selected"].as_str(), Some(expected));
    Ok(text)
}
