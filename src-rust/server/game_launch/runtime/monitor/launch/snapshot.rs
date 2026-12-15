//! 在进程启动边界按原始顺序分页。每页单独成行，正文不超过日志写者的 4096 字节预算。
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path, sync::LazyLock};

const MAX_ROWS: usize = 128;
const TRUNCATED: &str = "[TRUNCATED]";

fn escape(text: &str, limit: usize) -> String {
    static CONTROLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}\u2028\u2029]").expect("固定的控制字符范围"));
    if text.len() > limit {
        return TRUNCATED.into();
    }
    // 补上 JSON 不处理的不可见字符和行分隔符。非基本平面与原日志一样使用一对转义。
    let result =
        CONTROLS.replace_all(text, |item: &Captures<'_>| item[0].encode_utf16().map(|unit| format!(r"\u{unit:04x}")).collect::<String>());
    if result.len() > limit { TRUNCATED.into() } else { result.into_owned() }
}

fn display(text: &str) -> String {
    // 先限制输入再计算引号和转义后的实际字节数，超限项不暴露截断前缀。
    if text.len() > 384 {
        return TRUNCATED.into();
    }
    escape(&serde_json::to_string(text).expect("字符串可编码为 JSON"), 384)
}

pub(super) fn program_name(value: &Value) -> Value {
    let name = Path::new(value.as_str().unwrap_or_default()).file_name().and_then(|s| s.to_str()).unwrap_or_default();
    json!(escape(name, 160))
}

fn keys<'a>(plan: &'a Value, requested: &'a Value) -> Vec<&'a str> {
    let provided = plan["envProvenance"]["keys"].as_array().into_iter().flatten();
    let added = requested.as_array().into_iter().flatten();
    let explicit =
        plan["config"]["launch"]["env"].as_array().into_iter().flatten().filter_map(|row| row["key"].as_str()).filter(|s| !s.is_empty());
    // 不遍历宿主继承环境；合并已知来源并保留首次出现的位置，即使变量被多次覆盖。
    // 旧会话可能没有来源标记。仅使用宿主可信声明补全可记录的兼容层键。
    // 若历史记录缺失对应声明，仍保留本次快照已经明确标记的字段。
    let declarations = crate::server::game_launch::runtime::environment::authority().ok();
    let compat = declarations.into_iter().filter(|_| plan["proton"].is_object()).flat_map(|policy| policy.snapshot());
    let mut seen = HashSet::new();
    provided.chain(added).filter_map(Value::as_str).chain(compat).chain(explicit).filter(|key| seen.insert(*key)).collect()
}

fn environment_entry(key: &str, env: &Value) -> String {
    // 空串真实存在，与没有交付该变量的情况分开显示。
    let value = env[key].as_str().map_or_else(|| "[MISSING]".into(), display);
    format!("{}={value}", escape(key, 160))
}

fn pages(events: &mut Vec<Value>, (event, label, size): (&str, &str, usize), items: impl ExactSizeIterator<Item = String>) {
    // 先保存真实总数，超出显示范围的项不再转义或复制。
    let total = items.len();
    let rows: Vec<_> = items.take(MAX_ROWS).collect();
    // 空页明确标记没有传入值，以便与没有启动快照的旧版本日志区分。
    for start in (0..rows.len().max(1)).step_by(size) {
        let end = rows.len().min(start + size);
        let range = if end == 0 { String::new() } else { format!("{start}..{}", end - 1) };
        let body = if end == 0 { "[EMPTY]".into() } else { rows[start..end].join(" ") };
        let mut message = format!("{label}[{range}] (total={total}): {body}");
        // 只有尾页说明省略数量，范围只包含已显示项。
        if end == rows.len() && end < total {
            message.push_str(&format!(" [OMITTED {}]", total - end));
        }
        events.push(json!({"module":"application.launch","event":event,"level":"INFO","message":message}));
    }
}

pub(super) fn events(plan: &Value, requested: &Value) -> Vec<Value> {
    // 从实际执行的程序开始编号，包装器和空参数均占用独立槽位。
    let mut events = Vec::new();
    let command = plan["command"].as_array().map(Vec::as_slice).unwrap_or_default();
    let args = command.iter().map(|v| display(v.as_str().unwrap_or_default()));
    pages(&mut events, ("launch_arguments", "argv", 8), args);
    let names = keys(plan, requested);
    pages(&mut events, ("launch_environment", "env", 4), names.into_iter().map(|key| environment_entry(key, &plan["env"])));
    events
}
