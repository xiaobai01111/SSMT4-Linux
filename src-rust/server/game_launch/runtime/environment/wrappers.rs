//! 包装器只接收已验证的资源字段，用户配置始终作为 argv 数据传递。

use super::{invalid, policy, registry::tool, valid_name};
use crate::server::game_launch::runtime::tools::program;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::server::game_launch::runtime) struct Wrappers {
    // 未声明屏幕工具时仍可使用其他包装器。
    screen: Option<Screen>,
    #[serde(default)]
    // 用户选择其他显示端点后，宿主上报的分辨率不再适用。
    display_overrides: Vec<String>,
    #[serde(default)]
    // 次序从外层到内层，和最终命令的参数顺序一致。
    tools: Vec<Wrapper>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wrapper {
    // 布尔开关引用完整的运行档案路径。
    enabled: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Screen {
    name: String,
    size: String,
    refresh: String,
    fullscreen: String,
    width_arg: String,
    height_arg: String,
    refresh_arg: String,
    fullscreen_arg: String,
    // 使包装器只消费自己的参数，之后交付原游戏命令。
    separator: String,
}

pub(in crate::server::game_launch::runtime) fn launch_wrappers() -> io::Result<&'static Wrappers> {
    Ok(&policy()?.wrappers)
}

impl Wrappers {
    // 解析时验证类型，避免把开关名称误解成数值设置。
    pub(super) fn validate(&self, template: &Value) -> io::Result<()> {
        if self.tools.len() > 16
            || self.display_overrides.len() > 16
            || !self.display_overrides.iter().all(|key| valid_name(key))
            || !self.tools.iter().all(|item| tool(&item.name) && at(template, &item.enabled).is_boolean())
            || !self.screen.as_ref().is_none_or(|screen| screen.valid(template))
        {
            return Err(invalid());
        }
        Ok(())
    }

    // 程序解析只使用宿主已配置的可执行位置。
    pub(in crate::server::game_launch::runtime) fn command(&self, runtime: &Value) -> io::Result<Vec<Value>> {
        let mut argv = self.screen.as_ref().map(|screen| screen.command(runtime)).transpose()?.unwrap_or_default();
        for wrapper in self.tools.iter().filter(|item| at(runtime, &item.enabled) == true) {
            argv.push(json!(program(&wrapper.name)?));
        }
        Ok(argv)
    }

    // 报给桥接器的分辨率与实际包装计划使用同一来源。
    pub(in crate::server::game_launch::runtime) fn resolution(&self, config: &Value, host: Option<&String>) -> Value {
        let runtime = &config["runtime"];
        let managed = self.screen.as_ref().is_some_and(|screen| screen.managed(runtime));
        let overrides =
            config["launch"]["env"].as_array().into_iter().flatten().any(|row| self.display_overrides.iter().any(|key| row["key"] == *key));
        let declared = self.screen.as_ref().map(|screen| screen.size(runtime)).filter(|size| !size.is_empty());
        let size = declared.or_else(|| (!managed && !overrides).then_some(host).flatten().map(String::as_str));
        let Some((width, height)) = size.and_then(dimensions) else { return Value::Null };
        json!({"width":width.parse::<u32>().expect("已校验宽度"),"height":height.parse::<u32>().expect("已校验高度")})
    }
}

fn at<'a>(runtime: &'a Value, path: &str) -> &'a Value {
    runtime.pointer(path).unwrap_or(&Value::Null)
}

// 接受正整数字面量，禁止将尺寸字符串拆成额外选项。
fn dimensions(size: &str) -> Option<(&str, &str)> {
    let positive =
        |digits: &str| (1..=5).contains(&digits.len()) && !digits.starts_with('0') && digits.bytes().all(|byte| byte.is_ascii_digit());
    size.trim().split_once(['x', 'X']).filter(|(width, height)| positive(width) && positive(height))
}

impl Screen {
    // 开关只允许无空格的独立参数，顺序由命令格式固定。
    fn valid(&self, template: &Value) -> bool {
        let args = [&self.width_arg, &self.height_arg, &self.refresh_arg, &self.fullscreen_arg, &self.separator];
        args.into_iter().all(|arg| arg.starts_with('-') && tool(arg))
            && tool(&self.name)
            && at(template, &self.size).is_string()
            && at(template, &self.refresh).is_number()
            && at(template, &self.fullscreen).is_boolean()
    }

    fn size<'a>(&self, runtime: &'a Value) -> &'a str {
        at(runtime, &self.size).as_str().unwrap_or_default()
    }

    // 小于半赫兹的值取整后为零，保留宿主原刷新率。
    fn refresh(&self, runtime: &Value) -> Option<f64> {
        at(runtime, &self.refresh).as_f64().filter(|hz| *hz >= 0.5)
    }

    fn managed(&self, runtime: &Value) -> bool {
        self.refresh(runtime).is_some() || at(runtime, &self.fullscreen) == true
    }

    // 分辨率、刷新率和全屏设置分别生成参数。
    fn arguments(&self, runtime: &Value) -> io::Result<Vec<Value>> {
        let mut args = Vec::new();
        let size = self.size(runtime);
        if !size.is_empty() {
            let (w, h) = dimensions(size).ok_or_else(|| io::Error::other("虚拟屏幕分辨率须使用宽度x高度格式。"))?;
            args.extend([json!(self.width_arg), json!(w), json!(self.height_arg), json!(h)]);
        }
        if let Some(hz) = self.refresh(runtime) {
            args.extend([json!(self.refresh_arg), json!(hz.round().to_string())]);
        }
        if at(runtime, &self.fullscreen) == true {
            args.push(json!(self.fullscreen_arg));
        }
        Ok(args)
    }

    // 用户未用虚拟屏幕时，无需查找包装程序。
    fn command(&self, runtime: &Value) -> io::Result<Vec<Value>> {
        let mut args = self.arguments(runtime)?;
        if !args.is_empty() {
            args.insert(0, json!(program(&self.name)?));
            args.push(json!(self.separator));
        }
        Ok(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_options_remain_individual_arguments() -> io::Result<()> {
        let screen = launch_wrappers()?.screen.as_ref().ok_or_else(invalid)?;
        let runtime = json!({"proton":{"gamescopeResolution":" 1024X768 ","gamescopeRefresh":59.9,"gamescopeFullscreen":true}});
        assert_eq!(json!(screen.arguments(&runtime)?), json!(["-w", "1024", "-h", "768", "-r", "60", "-f"]));
        for invalid in ["0x10", "100x999999", "800x600 -f"] {
            assert!(screen.arguments(&json!({"proton":{"gamescopeResolution":invalid}})).is_err());
        }
        Ok(())
    }
}
