//! 桌面选择器只交付所选目录。编号、正文和文件名由同一套诊断报告规则产生。
use super::*;

pub(in crate::server::metadata) fn window_preview() -> io::Result<Value> {
    let (report, text) = current()?;
    // 状态和展示正文必须来自同一次读取，避免展示期间回执变化。
    let summary = serde_json::to_value(report.receipt)?;
    Ok(json!({"id":Uuid::new_v4().to_string(),"text":text,"receipt":summary["status"]}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    directory: String,
    id: String,
    text: String,
}

pub(in crate::server::metadata) fn window_save(input: impl Read) -> io::Result<Value> {
    let request: Selection = export_request(input)?;
    // 不重新读取恢复库。只允许与预览一致的规范字节和规范文件编号。
    validate_report(&request.text)?;
    let filename = export_name(&request.id)?;
    // 先固定目录，再以同一描述符执行发布和同步。未打开目录时不会留下文件，允许重新选择。
    let Ok(dir) = selected(&request.directory) else {
        return Ok(json!({"retry":true}));
    };
    let status = publish(&dir, &filename, &request.text)?;
    Ok(json!({"status":status,"filename":filename}))
}
