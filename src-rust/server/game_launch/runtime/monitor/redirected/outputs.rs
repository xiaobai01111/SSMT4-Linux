//! 只有明确重定向的输出需要文件采样。其他组件重复写出的控制台副本不再读取。
use super::*;
use crate::server::game_launch::runtime::environment;

fn proton(plan: &Value) -> Option<PathBuf> {
    // UMU 从 GAMEID 导出固定日志名，不能从游戏标题或目录内容猜测。
    let policy = &environment::diagnostics().ok()?.redirect;
    let env = &plan["env"];
    let id = env[&policy.identity].as_str()?.strip_prefix(&policy.prefix)?;
    let digits = (1..=10).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
    if id != policy.fallback && !digits {
        return None;
    }
    let directory = env[&policy.directory].as_str().or_else(|| plan["files"]["prefix"].as_str())?;
    if directory.is_empty() {
        return None;
    }
    Some(Path::new(directory).join(format!("{}{id}.log", policy.file_prefix)))
}

fn allowed(plan: &Value, path: &Path) -> Option<PathBuf> {
    let files = &plan["files"];
    let cwd = Path::new(files["cwd"].as_str()?);
    let file = cwd.join(path);
    let directory = file.parent()?;
    // 相对文件名按游戏工作目录解释，绝对路径也必须落在已登记的两个目录之一。
    let prefix = files["prefix"].as_str().map(Path::new);
    if directory.is_absolute() && (directory == cwd || Some(directory) == prefix) {
        return Some(file);
    }
    None
}

// 错误配置也留下状态，区分未生成文件和没有启用输出。
fn observe(mut source: Source, path: Option<&Path>, poll: &mut Poll) -> Source {
    let file = path.and_then(|p| allowed(poll.plan, p)).ok_or(Fault::Unsupported);
    if let Err(error) = file.and_then(|p| source.observe(&p, poll)) {
        source.failed(error, poll.sink);
    }
    source
}

pub(super) fn configured(poll: &mut Poll) -> Vec<Source> {
    let plan = poll.plan;
    let mut sources = Vec::new();
    let env = &plan["env"];
    // 兼容层把字符串 0 视作关闭，其余非空设置表示启用。
    // 无法核验采集规则时不观察任何文件，计划构造阶段会单独报告声明错误。
    let Ok(diagnostics) = environment::diagnostics() else { return sources };
    if !matches!(env[&diagnostics.redirect.switch].as_str(), None | Some("" | "0")) {
        let source = Source::new("proton", "runtime.proton");
        sources.push(observe(source, proton(plan).as_deref(), poll));
    }
    // 文件名和来源为固定映射。即使同目录的任意其他文件也不接受。
    for [key, name, kind, target] in &diagnostics.redirect.files {
        let Some(value) = env[key].as_str() else { continue };
        if value.is_empty() {
            continue;
        }
        let path = Path::new(value);
        let matched = (path.file_name() == Some(name.as_ref())).then_some(path);
        sources.push(observe(Source::new(kind, target), matched, poll));
    }
    sources
}
