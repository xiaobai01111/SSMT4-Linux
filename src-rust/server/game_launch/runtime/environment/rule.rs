//! 环境规则仅读取已验证的游戏档案与路径，重复键按声明顺序产生结果。

use super::{
    Authority, Bridge, Condition, Env, Inputs, invalid, valid_name,
    value::{self, Source},
};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashSet, io};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Rule {
    // 同一值可投影到多个变量。追加时逐键保留原有值，各键之间不能相互引用。
    #[serde(default)]
    keys: Vec<String>,
    bridge_key: Option<BridgeKey>,
    value: Source,
    #[serde(default)]
    when: Vec<Condition>,
    #[serde(default)]
    if_absent: bool,
    // 仅允许以已知分隔符拼接字面量，不能把多行文本解释为命令。
    append: Option<char>,
    // 记录默认值是否确由规则写出。下游日志配置据此尊重用户主动传入的空串。
    pub(super) marker: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum BridgeKey {
    Overrides,
    Legacy,
}

impl Rule {
    // 桥接角色通过本轮策略解析，与普通规则共用同一键校验。
    fn keys<'a>(&'a self, bridge: &'a Bridge) -> impl Iterator<Item = &'a str> {
        let alias = self.bridge_key.as_ref().map(|key| match key {
            BridgeKey::Overrides => bridge.overrides.as_str(),
            BridgeKey::Legacy => bridge.legacy.as_str(),
        });
        self.keys.iter().map(String::as_str).chain(alias)
    }

    pub(super) fn validate<'a>(
        &'a self,
        template: &Value,
        (authority, bridge): (&Authority, &Bridge),
        markers: &mut HashSet<&'a str>,
    ) -> io::Result<()> {
        if self.keys.is_empty() == self.bridge_key.is_none() || !self.when.iter().all(|c| c.valid(template)) || !self.value.valid(template)
        {
            return Err(invalid());
        }
        // 标记名属于整个输出对象，禁止覆盖系统记录或其它规则已登记的标记。
        if let Some(marker) = &self.marker
            && (!valid_name(marker) || marker == "keys" || !markers.insert(marker))
        {
            return Err(invalid());
        }
        let mut names = HashSet::new();
        if !self.keys(bridge).all(|key| self.permitted(key, authority) && names.insert(key)) {
            return Err(invalid());
        }
        Ok(())
    }

    fn permitted(&self, key: &str, authority: &Authority) -> bool {
        // 只有删除路径操作可以使用已有动态链接器路径，不得借此追加声明值。
        if matches!(self.value, Source::Context(value::Context::RemovePath { .. })) {
            return key == "LD_PRELOAD" && self.append.is_none();
        }
        valid_name(key) && authority.writable(key) && self.append.is_none_or(|sep| matches!(sep, ',' | ';' | ':'))
    }

    // 安装设置只展示独立的字面量。拼接、条件继承和值表达式由启动时求值。
    pub(super) fn previewable(&self) -> bool {
        matches!(self.value, Source::Context(value::Context::Text { .. })) && self.append.is_none() && !self.if_absent
    }

    pub(super) fn apply(&self, input: &Inputs<'_>, (inherited, written, bridge): (&Env, &mut Env, &Bridge)) -> io::Result<bool> {
        if !self.when.iter().all(|test| test.matches(input.runtime)) {
            return Ok(false);
        }
        let mut applied = false;
        for key in self.keys(bridge) {
            // 有意写入空串与没有写入需要区分；已有声明比继承环境优先。
            let existing = written.get(key).or_else(|| inherited.get(key));
            if self.if_absent && existing.is_some() {
                continue;
            }
            let previous = existing.map(String::as_str).unwrap_or_default();
            if let Some(value) = self.value.resolve(input, previous)? {
                written.insert(key.to_owned(), self.merge(previous, value));
                applied = true;
            }
        }
        Ok(applied)
    }

    // 追加到空值时省掉分隔符，避免空条目在兼容层中获得特殊含义。
    fn merge(&self, previous: &str, value: String) -> String {
        match self.append {
            Some(separator) if !previous.is_empty() => format!("{previous}{separator}{value}"),
            _ => value,
        }
    }
}
