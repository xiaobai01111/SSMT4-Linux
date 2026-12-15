//! 诊断开关和兼容层会话使用相同的变量名边界。资源不能指定宿主可执行文件或任意读写路径。
use super::{Authority, Graphics, invalid, valid_name};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashSet, io};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::game_launch::runtime) struct Bridge {
    // 各项仅选择输出键。目录均由已验证的会话计划提供。
    pub overrides: String,
    pub legacy: String,
    pub addon: String,
    pub library: String,
    pub install: String,
    pub read: String,
    pub write: String,
}

impl Bridge {
    pub(super) fn validate(&self, authority: &Authority) -> io::Result<()> {
        let mut keys = HashSet::new();
        let names = [&self.overrides, &self.legacy, &self.addon, &self.library, &self.install, &self.read, &self.write];
        // 禁止混用只读与可写的路径表，禁止替换工具、前缀或启动动作。
        if names.into_iter().all(|name| valid_name(name) && authority.writable(name) && keys.insert(name)) {
            Ok(())
        } else {
            Err(invalid())
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::game_launch::runtime) struct Diagnostics {
    pub redirect: Redirect,
    pub debug: String,
    pub category: String,
    // 保持声明顺序，方便对照日志设置中的频道。
    pub channels: Vec<[String; 2]>,
    pub rules: Vec<Diagnostic>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::game_launch::runtime) struct Diagnostic {
    pub key: String,
    // 库与组件条件都只限制是否追加本条开关，不能触发安装或加载。
    pub library: Option<String>,
    pub component: Option<String>,
    // 前者检查已解析的环境值，后者还要求默认值的写入凭据。
    pub requires: Option<[String; 2]>,
    pub replace: Option<[String; 2]>,
    channel: Option<String>,
    levels: Option<[String; 5]>,
    fallback: Option<String>,
}

// 重定向仅指定日志名称和环境键。实际目录必须仍是本次计划授权的工作目录或前缀。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::server::game_launch::runtime) struct Redirect {
    pub switch: String,
    pub directory: String,
    pub identity: String,
    pub prefix: String,
    pub fallback: String,
    pub file_prefix: String,
    pub files: Vec<[String; 4]>,
}

impl Redirect {
    // 文件名和通道都不得包含路径分隔符；拒绝将诊断开关借作进程控制变量。
    fn validate(&self, authority: &Authority) -> io::Result<()> {
        let keys = [&self.switch, &self.directory, &self.identity];
        if !keys.into_iter().all(|key| valid_name(key) && authority.writable(key)) || authority.reserved(&self.switch) {
            return Err(invalid());
        }
        let fragments = [&self.prefix, &self.fallback, &self.file_prefix];
        if !fragments.into_iter().all(|s| valid_fragment(s)) || self.files.len() > 32 {
            return Err(invalid());
        }
        self.validate_files()
    }

    // 检查所有重定向项后才允许按绝对路径或工作目录定位日志。
    fn validate_files(&self) -> io::Result<()> {
        for [key, name, source, target] in &self.files {
            if !valid_name(key) || !name.ends_with(".log") || ![name, source, target].into_iter().all(|s| valid_fragment(s)) {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

impl Diagnostics {
    pub(super) fn validate(&self, authority: &Authority, graphics: &Graphics) -> io::Result<()> {
        // 只有声明了特殊标记的默认值能被采集器覆盖。其它环境项均尊重继承值。
        let safe = |name: &str| valid_name(name) && authority.writable(name) && !authority.reserved(name);
        self.redirect.validate(authority)?;
        if !safe(&self.debug) || !self.channels.iter().flatten().all(|name| valid_name(name)) {
            return Err(invalid());
        }
        for rule in &self.rules {
            if !safe(&rule.key) || !rule.valid() || !graphics.registered(&rule.component) {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

impl Diagnostic {
    fn valid(&self) -> bool {
        // 可选宿主依赖必须是库名。只在既有系统目录中检查可读性，不允许资源拼接路径。
        let library = self.library.as_deref().is_none_or(valid_library);
        let mapping = self.channel.is_some() == self.levels.is_some() && (self.channel.is_some() || self.fallback.is_some());
        let mut values = self.levels.iter().flatten().chain(self.fallback.iter());
        library && mapping && values.all(|value| !value.contains('\0'))
    }

    pub(in crate::server::game_launch::runtime) fn applicable(&self, graphics: &Graphics, plan: &Value) -> bool {
        // 与启动计划共用组件启用条件，关闭图形层时不能仅为日志启用它。
        graphics.enabled(&self.component, &plan["config"]["runtime"])
            && self.requires.as_ref().is_none_or(|[key, expected]| plan["env"][key] == *expected)
    }

    pub(in crate::server::game_launch::runtime) fn value(&self, settings: &Value) -> Option<&str> {
        // 长期配置最多选择 DEBUG，防止 TRACE 自动触发兼容层的高开销原生追踪。
        let level = self.channel.as_ref().and_then(|name| settings[name].as_str());
        let index = ["OFF", "ERROR", "WARN", "INFO", "DEBUG", "TRACE"].iter().position(|name| Some(*name) == level).map(|i| i.min(4));
        // 未映射时可以沿用声明的默认值，显式空映射则保留上游行为。
        let selected = index.zip(self.levels.as_ref()).map(|(i, values)| &values[i]).or(self.fallback.as_ref());
        selected.map(String::as_str).filter(|text| !text.is_empty())
    }
}

fn valid_library(name: &str) -> bool {
    name.starts_with("lib") && valid_fragment(name)
}

// 文件片段不得表示上级目录，长度上限留出用户标识和后缀。
fn valid_fragment(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && name.len() <= 128 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
