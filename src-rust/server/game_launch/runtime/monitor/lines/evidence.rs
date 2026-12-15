//! 只从明确的自报标头中提取已定义的证据字段，普通文本不能改写进程状态。

use super::policy::{Pattern, captures, limited, literal, require, token};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io};

// 只在通过兼容层标头识别后传入函数与正文两段，不解释其它进程的输出。
pub(super) struct Api<'a> {
    pub(super) function: &'a str,
    pub(super) body: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
// 高级证据按用途保存，用固定协议字段发布，资源不能命名任意输出字段。
pub(in crate::server::game_launch::runtime::monitor) struct Evidence {
    version: Pattern,
    driver: Pattern,
    adapter: Pattern,
    priority: Pattern,
    api: BTreeMap<String, ApiReport>,
    device: Device,
    crash: Fault,
    loader_failure: LoaderFailure,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
// 某个 API 模块可声明单独的版本和构建形式，与普通文本自报独立。
struct ApiReport {
    component: String,
    version: Pattern,
    build: Pattern,
    initialization: Pattern,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
// 模块和代码为声明的安全标识，事件类型与原生输出无关。
struct Fault {
    pattern: Pattern,
    module: String,
    code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
// 设备丢失同时要求错误码和返回值、错误等级或明确的失败证据。
struct Device {
    fault: Fault,
    proof: Pattern,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
// 只供进程退出归因使用，避免把原始模块加载错误混入状态。
struct LoaderFailure {
    module: String,
    pattern: Pattern,
}

impl Evidence {
    // 候选交付也核对每种证据捕获的字段数量及标识范围。
    pub(super) fn validate(&self) -> io::Result<()> {
        let fields = [captures(&self.version, 2), captures(&self.driver, 1), captures(&self.adapter, 1)];
        require(fields.into_iter().all(|field| field), "组件、驱动和设备的自报字段")?;
        require(limited(&self.api) && self.api.iter().all(|(module, rule)| token(module) && rule.valid()), "API 自报字段")?;
        self.device.fault.validate()?;
        self.crash.validate()?;
        require(token(&self.loader_failure.module), "依赖加载失败证据")
    }

    pub(super) fn annotate(&self, raw: &str, event: &mut Value, (api, initialization): (Option<Api<'_>>, bool)) {
        if self.fault(raw, event) {
            return;
        }
        self.versions(raw, &mut event["fields"]);
        if initialization {
            event["fields"]["initializationObserved"] = true.into();
        }
        let report = event["module"].as_str().and_then(|module| self.api.get(module));
        if let Some((report, api)) = report.zip(api) {
            report.record(api, event);
        }
    }

    fn versions(&self, raw: &str, fields: &mut Value) {
        if let Some(ids) = entire(&self.version, raw) {
            // 结构字段使用有界标识，不能借资源中的捕获组复制完整路径或控制文本。
            if let Some((component, version)) = bounded(&ids, 1).zip(bounded(&ids, 2)) {
                fields["reportedComponent"] = json!(component);
                fields["reportedVersion"] = json!(version);
            }
            return;
        }
        if let Some(driver) = capture(&self.driver, raw) {
            fields["reportedDriver"] = json!(driver);
        } else if let Some(adapter) = capture(&self.adapter, raw) {
            fields["reportedAdapter"] = json!(adapter);
        }
    }

    // 明确故障优先于版本或初始化证据，避免同一行产生不相干的事实。
    fn fault(&self, raw: &str, event: &mut Value) -> bool {
        if self.device.reported(raw, &event["level"]) {
            self.device.fault.record("device_lost_reported", event);
        } else if self.crash.pattern.is_match(raw) {
            self.crash.record("runtime_crash", event);
        } else {
            return false;
        }
        true
    }

    pub(in crate::server::game_launch::runtime::monitor) fn priority(&self, raw: &str) -> bool {
        // 延续严重故障的单独处理额度，命中优先队列不等于故障已经发生。
        self.priority.is_match(raw)
    }

    // 必须在已分类的模块和等级上核对完整状态，才参与启动错误归因。
    pub(in crate::server::game_launch::runtime::monitor) fn loader_failed(&self, event: &Value) -> bool {
        event["module"] == self.loader_failure.module
            && event["level"] == "ERROR"
            && event["message"].as_str().is_some_and(|raw| self.loader_failure.pattern.is_match(raw))
    }
}

impl ApiReport {
    fn valid(&self) -> bool {
        literal(&self.component) && captures(&self.version, 1) && captures(&self.build, 1)
    }

    fn record(&self, api: Api<'_>, event: &mut Value) {
        // 版本或构建即使来自初始化函数也只是版本事实。
        if let Some(version) = capture(&self.version, api.body) {
            event["fields"]["reportedComponent"] = json!(self.component);
            event["fields"]["reportedVersion"] = json!(version);
        } else if let Some(build) = capture(&self.build, api.body) {
            event["fields"]["reportedBuild"] = json!(build);
        } else if event["level"] == "INFO" && self.initialization.is_match(api.function) {
            event["fields"]["initializationObserved"] = true.into();
        }
    }
}

impl Device {
    fn reported(&self, raw: &str, level: &Value) -> bool {
        self.fault.pattern.is_match(raw) && (level == "ERROR" || raw == self.fault.code || self.proof.is_match(raw))
    }
}

impl Fault {
    fn validate(&self) -> io::Result<()> {
        require(token(&self.module) && token(&self.code), "故障模块和代码")
    }

    fn record(&self, name: &str, event: &mut Value) {
        event["module"] = json!(self.module);
        event["event"] = json!(name);
        event["level"] = json!("ERROR");
        event["code"] = json!(self.code);
    }
}

fn capture<'a>(rule: &Pattern, raw: &'a str) -> Option<&'a str> {
    bounded(&entire(rule, raw)?, 1)
}

// 版本和设备名称必须覆盖完整消息，同一行内的子串没有证据资格。
fn entire<'a>(rule: &Pattern, raw: &'a str) -> Option<regex::Captures<'a>> {
    let fields = rule.captures(raw)?;
    let matched = fields.get(0)?;
    (matched.start() == 0 && matched.end() == raw.len()).then_some(fields)
}

// 捕获的第三方标识只用于证据，不参与宿主命令、日志路由或故障恢复。
fn bounded<'a>(fields: &regex::Captures<'a>, index: usize) -> Option<&'a str> {
    let value = fields.get(index)?.as_str();
    literal(value).then_some(value)
}
