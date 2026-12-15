//! 桌面页面读写界面与窗口行为。宿主复用 Config 的目录锁、迁移和原子保存。

use super::{Config, LANGUAGE, Scope, Settings, invalid};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, ffi::OsString, io};

const THEMES: [&str; 3] = ["dark", "light", "system"];

#[derive(Deserialize)]
struct Slider {
    min: u8,
    max: u8,
    default: u8,
}

impl Slider {
    // 超界或含小数的输入不能写入；读取旧配置时该项回退到默认值。
    fn bounded_value(&self, text: &str) -> Option<u8> {
        let value = text.parse().ok()?;
        (self.min..=self.max).contains(&value).then_some(value)
    }
}

#[derive(Deserialize)]
struct Appearance {
    ranges: BTreeMap<String, Slider>,
    switches: BTreeMap<String, bool>,
}

impl Appearance {
    // 布尔项只接受序列化后的 true 或 false，避免把损坏文本误认为关闭。
    fn accepts(&self, key: &str, text: &str) -> bool {
        if let Some(range) = self.ranges.get(key) {
            return range.bounded_value(text).is_some();
        }
        let boolean =
            self.switches.contains_key(key) || matches!(key, "closeToTray" | "confirmExit" | "checkUpdatesOnStart" | "includePrereleases");
        boolean && text.parse::<bool>().is_ok()
    }

    /// 在 Config 持有目录锁期间一次清除本页字段，主题、语言和扩展字段仍归各自页面管理。
    fn reset(&self, fields: &mut Settings) {
        fields.retain(|key, _| !self.ranges.contains_key(key) && !self.switches.contains_key(key));
    }

    /// 只输出已知的外观字段。旧版配置缺项时补全回执，不改写原文件。
    fn snapshot(&self, fields: &Settings) -> BTreeMap<&str, Value> {
        let mut result = BTreeMap::new();
        for (key, range) in &self.ranges {
            let stored = fields.get(key).and_then(|s| range.bounded_value(s));
            result.insert(key.as_str(), Value::from(stored.unwrap_or(range.default)));
        }
        for (key, default) in &self.switches {
            let stored = fields.get(key).and_then(|s| s.parse::<bool>().ok());
            result.insert(key.as_str(), Value::from(stored.unwrap_or(*default)));
        }
        result
    }
}

/// 空参数读取当前选择。写入每次只替换一个已知字段或重置整组外观。
fn change<'a>(args: &'a [OsString], appearance: &Appearance) -> io::Result<Option<(&'a str, &'a str)>> {
    if args.is_empty() {
        return Ok(None);
    }
    let [key, value] = args else {
        return Err(invalid("界面设置写入需要键和值"));
    };
    // 这里先验证请求，拒绝的值不会触发配置迁移或创建用户目录。
    match (key.to_str(), value.to_str()) {
        (Some("theme"), Some(value)) if THEMES.contains(&value) => Ok(Some(("theme", value))),
        (Some(LANGUAGE), Some(value @ ("zh-CN" | "en"))) => Ok(Some((LANGUAGE, value))),
        (Some("appearance"), Some("default")) => Ok(Some(("appearance", "default"))),
        (Some(key), Some(value)) if appearance.accepts(key, value) => Ok(Some((key, value))),
        _ => Err(invalid("界面设置的键或值不受支持")),
    }
}

/// 英文地区变体共用英语界面。其他历史语言标记回退显示时仍留在磁盘上。
fn language(fields: &Settings) -> &'static str {
    let language = fields[LANGUAGE].split('-').next().unwrap_or_default();
    if language.eq_ignore_ascii_case("en") { "en" } else { "zh-CN" }
}

// 其他进程只读取归一化语言，不接收整个设置文档，也不在启动游戏时迁移配置。
pub(crate) fn ui_language() -> io::Result<&'static str> {
    Ok(language(&Config::for_user()?.observe(Scope::Global)?))
}

fn snapshot(fields: &Settings, appearance: &Appearance) -> Value {
    let stored_theme = fields.get("theme").map(String::as_str);
    let theme = stored_theme.filter(|value| THEMES.contains(value)).unwrap_or("dark");
    let language = language(fields);
    // 旧配置沿用直接关窗退出的行为，布尔文本必须明确为 true 才启用。
    let enabled = |key| fields.get(key).is_some_and(|value| value == "true");
    json!({ "theme": theme, "language": language, "appearance": appearance.snapshot(fields),
        "closeToTray": enabled("closeToTray"), "confirmExit": enabled("confirmExit"),
        "checkUpdatesOnStart": enabled("checkUpdatesOnStart"), "includePrereleases": enabled("includePrereleases") })
}

/// 只有完成替换后的配置才能作为成功回执交还渲染进程。
pub fn ui_preferences(args: &[OsString], output: impl io::Write) -> io::Result<()> {
    // 首页游戏和令牌各有独立回执，普通偏好仍只包含界面与窗口设置。
    match args {
        [action, rest @ ..] if action == "home-games" => super::home_games::command(rest, output, false),
        // CLI 也能请求结构化诊断。窗口写入权限不能依赖是否开启了日志管道。
        [action, rest @ ..] if action == "desktop-home-games" => super::home_games::command(rest, output, true),
        [action, rest @ ..] if action == "github-token" => super::github_token::command(rest, output),
        _ => interface_preferences(args, output),
    }
}

fn interface_preferences(args: &[OsString], output: impl io::Write) -> io::Result<()> {
    // 数值边界与页面滑块共用构建资源，子进程运行时不依赖源码目录。
    let appearance = toml::from_str(include_str!("../../../src/shared/appearance.toml")).map_err(io::Error::other)?;
    let edit = change(args, &appearance)?;
    let config = Config::for_user()?;
    let fields = match edit {
        Some(("appearance", "default")) => config.save(Scope::Global, |fields| appearance.reset(fields)),
        Some((key, value)) => config.save(Scope::Global, |fields| {
            fields.insert(key.into(), value.into());
        }),
        None => config.observe(Scope::Global),
    }?;
    serde_json::to_writer(output, &snapshot(&fields, &appearance))?;
    Ok(())
}
