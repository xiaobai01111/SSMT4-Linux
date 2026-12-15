//! 只向本次游戏进程追加受支持的日志开关，不改变宿主环境。
use super::super::super::{entry, environment};
use super::super::lines::is_proton_build;
use super::{Value, json};
use crate::server::proton::Kind;
use rustix::fs::Access;
use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, path::Path};

// 版本和能力仅为附加证据。读取失败或非普通文件均视作未知，不执行脚本。
fn prefix(path: &Path, limit: u64) -> Option<String> {
    // 先以非阻塞方式打开再确认类型，避免路径被替换成管道时阻塞启动。
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn warns(level: &str) -> bool {
    matches!(level, "WARN" | "INFO" | "DEBUG" | "TRACE")
}

fn wine(settings: &Value, policy: &environment::Diagnostics) -> String {
    let root = settings[&policy.category].as_str().unwrap_or_default();
    let mut flags = "-all".to_owned();
    if root != "OFF" {
        flags.push_str(",err+all");
    }
    if warns(root) {
        flags.push_str(",warn+all");
    }
    // 继承根级别的频道沿用原有过滤，只为明确覆盖的频道补充开关。
    for [name, channel] in &policy.channels {
        let level = settings[format!("{}.{name}", policy.category)].as_str().unwrap_or(root);
        apply_channel(&mut flags, channel, (root, level));
    }
    flags
}

fn apply_channel(flags: &mut String, channel: &str, (root, level): (&str, &str)) {
    if level != root {
        let err = if level == "OFF" { '-' } else { '+' };
        let warn = if warns(level) { '+' } else { '-' };
        flags.push_str(&format!(",err{err}{channel},warn{warn}{channel}"));
    }
    // 继承 DEBUG 时也须逐频道启用 fixme，避免开启全局追踪。
    if matches!(level, "DEBUG" | "TRACE") {
        flags.push_str(&format!(",fixme+{channel}"));
    }
}

fn host_library(name: &str) -> bool {
    // 宿主可见性只用于决定是否写入日志选项，不能作为容器内加载的证据。
    let arch = match std::env::consts::ARCH {
        "x86" => "i386",
        arch => arch,
    };
    let multiarch = format!("/usr/lib/{arch}-linux-gnu");
    ["/usr/lib", "/usr/lib64", &multiarch].iter().any(|dir| entry::file(&Path::new(dir).join(name), Access::READ_OK).is_some())
}

struct Settings<'a> {
    plan: &'a mut Value,
    levels: &'a Value,
    // 生命周期字段只登记新写入的变量名，快照页另从最终环境取值。
    requested: Vec<&'static str>,
}

impl Settings<'_> {
    fn set(&mut self, key: &'static str, value: &str, marker: Option<&[String; 2]>) {
        let custom = self.plan["config"]["launch"]["env"].as_array().into_iter().flatten().any(|row| row["key"] == key);
        // 只允许替换有来源证明并且没有再次改动的默认值。继承的空串也算显式选择。
        let replace = marker.is_some_and(|[name, default]| self.plan["envProvenance"][name] == true && self.plan["env"][key] == *default);
        let inherited = self.plan["env"].get(key).is_some();
        if custom || (!replace && inherited) {
            return;
        }
        self.plan["env"][key] = json!(value);
        self.requested.push(key);
    }

    fn apply(&mut self, policy: &'static environment::Diagnostics) {
        let Ok(graphics) = environment::graphics() else { return };
        for rule in &policy.rules {
            // 先检查声明和日志级别，仅在实际需要写入时访问宿主库目录。
            if !rule.applicable(graphics, self.plan) {
                continue;
            }
            let value = rule.value(self.levels).filter(|_| rule.library.as_deref().is_none_or(host_library));
            if let Some(value) = value {
                self.set(&rule.key, value, rule.replace.as_ref());
            }
        }
    }

    fn proton(&mut self, fields: &mut Value, policy: &'static environment::Diagnostics) {
        let root = Path::new(self.plan["files"]["proton"].as_str().unwrap_or_default());
        if !root.is_absolute() {
            return;
        }
        let Some(kind) = self.plan["proton"]["component"].as_str().and_then(|id| Kind::resolve(id).ok()) else { return };
        if let Some(build) = reported_build(root, kind) {
            fields["protonBuild"] = json!(build);
        }
        // 只有声明的启动入口提供调试能力标记时，才向游戏进程写入日志开关。
        if kind.executable().and_then(|entry| prefix(&root.join(entry), 384 * 1024)).is_some_and(|text| text.contains(&policy.debug)) {
            self.set(&policy.debug, &wine(self.levels, policy), None);
        }
    }
}

// 构建号只读声明中的小型版本文件，校验方式与运行日志一致。
fn reported_build(root: &Path, kind: Kind) -> Option<String> {
    let version = prefix(&root.join(kind.version_file()?), 128)?;
    let build = version.split('\n').next()?.trim();
    is_proton_build(build).then(|| build.to_owned())
}

pub(super) fn configure(plan: &mut Value, levels: &Value) -> Value {
    let mut fields = json!({"requested":[]});
    // 旧会话没有可用声明时保留现有环境，不自行推断日志变量。
    let Ok(policy) = environment::diagnostics() else {
        return fields;
    };
    // 原生程序同样可能使用 Vulkan 或 GStreamer，只有兼容层开关依赖 Proton。
    let mut settings = Settings { plan, levels, requested: Vec::new() };
    if settings.plan["proton"].is_object() {
        settings.proton(&mut fields, policy);
    }
    settings.apply(policy);
    fields["requested"] = json!(settings.requested);
    fields
}
