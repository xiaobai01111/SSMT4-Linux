//! 会话配置只投影宿主刚解析的运行事实。桥接器不接触用户档案和整份环境变量。
use super::super::environment;
use super::{MigotoMode, error};
use serde_json::{Value, json};
use std::io;

pub(super) const FILE: &str = "bridge-config.toml";

pub(in crate::server::game_launch::runtime) fn validate_protocol(mode: MigotoMode) -> io::Result<()> {
    mode.bridge_strategy()?;
    let loader = mode.definition();
    environment::graphics()?
        .require_loader_components(&loader.graphics_api, &loader.required)
        .map_err(|reason| error(&format!("加载器资源 {} 的 {reason}", mode.folder())))
}

// 同一个渲染器可供多个加载器使用，各自声明的附加依赖可以不同。
pub(in crate::server::game_launch::runtime) fn requirements(mode: MigotoMode, runtime: &Value) -> io::Result<()> {
    let graphics = environment::graphics()?;
    validate_protocol(mode)?;
    let loader = mode.definition();
    graphics.require(&loader.graphics_api, runtime, environment::Route::Loader)?;
    loader.required.iter().try_for_each(|id| component(id, runtime))
}

// 单个缺失项只报告自身的名称，预检不会把第一项错误套用到其余组件。
pub(super) fn component(id: &str, runtime: &Value) -> io::Result<()> {
    let selected = environment::graphics()?
        .components()
        .iter()
        .find(|item| item.id == id)
        .ok_or_else(|| error(&format!("加载器引用了未登记的环境组件 {id}。")))?;
    if selected.matches(runtime) { Ok(()) } else { Err(error(&format!("加载器需要启用 {}。", selected.label))) }
}

// 部署目录只标识任务，不能拿任务号或导入器名代替清单中的游戏 ID。
pub(super) fn complete(plan: &mut Value, input: &Value, mode: MigotoMode) -> io::Result<()> {
    let game =
        input["migoto"]["gameId"].as_str().filter(|id| !id.trim().is_empty()).ok_or_else(|| error("桥接器缺少已登记的游戏标识。"))?;
    if input["gameId"].as_str().is_some_and(|id| id != game) {
        return Err(error("加载器声明与当前游戏不匹配，请重新读取游戏资源。"));
    }
    let loader = mode.definition();
    let runtime = &plan["config"]["runtime"];
    // 用户启用的可选组件也会影响本次运行，和加载器的必需组件分开交付。
    let enabled: Vec<_> = environment::graphics()?.components().iter().filter(|item| item.matches(runtime)).map(|item| &item.id).collect();
    let resolved = json!({"runtime":runtime["mode"],"required":loader.required,"enabled":enabled});
    // 协议版本只描述配置格式。选择的接口、加载器和游戏身份均取自同一份计划。
    let config = &mut plan["bridge"]["config"];
    config["schemaVersion"] = json!(4);
    config["backend"] = json!(loader.graphics_api);
    config["identity"] = json!({"gameId":game,"channel":input["target"]["channel"].as_str().unwrap_or_default()});
    config["loader"] = json!({"id":mode,"protocol":loader.protocol,"graphicsApi":loader.graphics_api});
    config["environment"] = resolved;
    Ok(())
}

// 逐表调用 TOML 编码器，避免在玩家的多行参数或带点号的文件名中插入注释。
pub(super) fn encode(config: &Value) -> io::Result<Vec<u8>> {
    let mut table = toml::Table::try_from(config).map_err(io::Error::other)?;
    // 导入器签名在启动前才可用，预览和不使用导入器的会话均省略这个表。
    let mut sections = String::new();
    for (key, purpose) in [
        ("identity", "登记的游戏和渠道"),
        ("game", "已解析的启动入口、工作目录和参数"),
        ("loader", "本次启用的加载器、执行协议和图形接口"),
        ("environment", "所需组件和本次实际启用的运行环境"),
        ("paths", "已核验的导入器目录和游戏正文"),
        ("migoto", "导入器的执行选项"),
        ("signatures", "启动前复核的运行库签名"),
    ] {
        if let Some(value) = table.remove(key) {
            let section = toml::Table::from_iter([(key.to_owned(), value)]);
            let text = toml::to_string(&section).map_err(io::Error::other)?;
            sections.push_str(&format!("\n# {purpose}\n{text}"));
        }
    }
    let header = toml::to_string(&table).map_err(io::Error::other)?;
    Ok((header + &sections).into_bytes())
}

// 两种预检都保留已核验的路径，调用方可以指出需要更新的具体副本。
pub(super) fn checked_bridge(value: Value) -> io::Result<Value> {
    compatible(super::path(&value))?;
    Ok(value)
}

// 标记仅用于提示升级，不授予文件信任。实际会话在受管副本上再检查一次，不能沿用上次预检。
pub(super) fn compatible(path: &std::path::Path) -> io::Result<()> {
    use std::io::Read;
    const MARKER: &[u8] = b"SSMT4_BRIDGE_CONFIG_TOML_V4";
    let mut source = std::fs::File::open(path)?.take(128 * 1024 * 1024);
    let mut block = [0u8; 16384];
    let mut saved = 0;
    // 保留跨块的候选前缀。超限、旧版本或被替换的文件都不能降级为旧版配置。
    loop {
        let count = source.read(&mut block[saved..])?;
        if count == 0 {
            return Err(error("桥接器不支持 TOML v4 配置，请更新并重新部署桥接器。"));
        }
        let total = saved + count;
        if block[..total].windows(MARKER.len()).any(|chunk| chunk == MARKER) {
            return Ok(());
        }
        saved = total.min(MARKER.len() - 1);
        block.copy_within(total - saved..total, 0);
    }
}

#[cfg(test)]
mod tests;
