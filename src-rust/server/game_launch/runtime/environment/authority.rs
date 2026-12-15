//! 兼容层身份只能由已核验的目录与可信运行声明生成。用户环境与继承环境共用同一份保留名单。
use super::{Env, Inputs, invalid, valid_name};
use serde::Deserialize;
use std::{collections::HashSet, io};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::game_launch::runtime) struct Authority {
    // 路径和启动动作各自独占一个变量，不能再由普通环境规则赋值。
    prefix: String,
    tool: String,
    verb: String,
    argument: String,
    keys: Vec<String>,
    namespaces: Vec<String>,
    // 仅补充在旧快照中没有来源标记的兼容层字段，不能遍历所有继承项。
    snapshot: Vec<String>,
}

// 宿主通信和系统搜索路径是进程隔离边界。资源可以增加保留键，不能解除这些保护。
fn private(key: &str) -> bool {
    key.starts_with("SSMT4_") || key.starts_with("ELECTRON_")
}

pub(super) fn protected(key: &str) -> bool {
    private(key) || key.starts_with("LD_") || matches!(key, "PATH" | "HOME" | "SHELL")
}

impl Authority {
    fn bindings(&self) -> [&str; 3] {
        [&self.prefix, &self.tool, &self.verb]
    }

    pub(super) fn validate(&self) -> io::Result<()> {
        let mut names = HashSet::new();
        let mut entries = self.bindings().into_iter().chain(self.keys.iter().map(String::as_str));
        if !entries.all(|s| valid_name(s) && !protected(s) && names.insert(s)) {
            return Err(invalid());
        }
        if !self.valid_namespaces() || !self.valid_snapshot() || !valid_name(&self.argument) {
            return Err(invalid());
        }
        Ok(())
    }

    // 仅允许命名空间前缀。空串或普通字母前缀会误删程序需要继承的正常环境。
    fn valid_namespaces(&self) -> bool {
        self.namespaces.iter().all(|name| valid_name(name) && name.ends_with('_') && name.len() > 1 && !protected(name))
    }

    fn valid_snapshot(&self) -> bool {
        self.snapshot.len() <= 128 && self.snapshot.iter().all(|name| valid_name(name) && !protected(name))
    }

    // 桌面环境中的 PATH、HOME 等仍需传给游戏，不能随旧会话的身份一起删除。
    pub(super) fn reserved(&self, key: &str) -> bool {
        private(key)
            || self.bindings().contains(&key)
            || self.keys.iter().any(|name| name == key)
            || self.namespaces.iter().any(|prefix| key.starts_with(prefix))
    }

    // 仅应用到资源声明，不改变用户显式配置游戏进程环境的既有权限。
    pub(super) fn writable(&self, key: &str) -> bool {
        !protected(key) && !self.bindings().contains(&key)
    }

    pub(super) fn bind(&self, input: &Inputs<'_>, env: &mut Env) {
        if super::registry::mode(input.runtime).is_ok_and(|mode| mode.protocol() == super::super::RuntimeMode::Proton) {
            // 独立环境查询允许尚未解析工具路径，启动计划则始终提供已核验的实际目录。
            env.insert(self.prefix.clone(), input.files["prefix"].as_str().unwrap_or_default().to_owned());
            env.insert(self.tool.clone(), input.files["proton"].as_str().unwrap_or_default().to_owned());
            env.insert(self.verb.clone(), self.argument.clone());
        }
    }

    pub(in crate::server::game_launch::runtime) fn tool(&self) -> &str {
        &self.tool
    }

    pub(in crate::server::game_launch::runtime) fn argument(&self) -> &str {
        &self.argument
    }

    pub(in crate::server::game_launch::runtime) fn snapshot(&self) -> impl Iterator<Item = &str> {
        self.snapshot.iter().map(String::as_str)
    }
}
