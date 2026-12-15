//! 系统选择器只提交路径。会话回执在主进程按文档隔离，页面只收到公开视图和随机标识。
use super::*;
use crate::server::filesystem::{open_existing, open_local_file, published_unsynced, write_new_at};
use std::{io::Write, os::unix::fs::MetadataExt, path::PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pick {
    path: PathBuf,
}

fn selected(input: impl Read) -> io::Result<PathBuf> {
    let Pick { path } = request(input)?;
    if !path.is_absolute() {
        return Err(invalid_package());
    }
    Ok(path)
}

// 读取前后检查同一份句柄，即使文件被替换，也不按路径重读或将恢复码交给其他文件。
fn snapshot(input: impl Read) -> io::Result<Value> {
    let path = selected(input)?;
    // 沿用宿主的真实目录与普通文件检查，链接和 FIFO 不得成为候选。
    let parent = open_existing(path.parent().ok_or_else(invalid_package)?)?;
    let file = open_local_file(&parent, path.file_name().ok_or_else(invalid_package)?, |_| Ok(()))?.ok_or_else(invalid_package)?;
    let before = file.metadata()?;
    if !(1..=PACKAGE_LIMIT as u64).contains(&before.len()) {
        return Err(invalid_package());
    }
    // 额外读取一字节，检测读取期间超出上限的文件。
    let mut text = String::new();
    (&file).take(PACKAGE_LIMIT as u64 + 1).read_to_string(&mut text)?;
    let after = file.metadata()?;
    // 只在大小、修改时间和元数据变动时间都未改变时交付候选。
    let stamp = |m: &std::fs::Metadata| (m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
    if text.len() as u64 != before.len() || stamp(&before) != stamp(&after) {
        return Err(invalid_package());
    }
    Ok(json!({"ticket":text,"value":{"status":"selected","id":Uuid::new_v4()}}))
}

fn save(input: impl Read) -> io::Result<Value> {
    // 先固定物理目录再导出，恢复码单独交付，绝不写入公开包。
    let directory = open_existing(&selected(input)?)?;
    let backup = export()?;
    let payload = backup["packageText"].as_str().ok_or_else(invalid_package)?;
    let name = format!("ssmt4-settings-{}.toml", Uuid::new_v4());
    // 已发布但未同步目录时保留成品并独立报告该状态。
    let status = match write_new_at(&directory, name.as_ref(), |file| file.write_all(payload.as_bytes())) {
        Ok(()) => "saved",
        Err(e) if published_unsynced(&e) => "publishedUnsynced",
        Err(e) => return Err(e),
    };
    Ok(json!({"value":{"filename":name,"recoveryCode":backup["recoveryCode"],"status":status}}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Verify {
    ticket: String,
    recovery_code: String,
    id: Uuid,
}

fn verify(input: impl Read, preview: bool) -> io::Result<Value> {
    let Verify { ticket, recovery_code, id } = request(input)?;
    // 只组装已有签名核验接口需要的字段；文档 ID 不参与密码学验证。
    let mut body = json!({"packageText":ticket,"recoveryCode":recovery_code});
    let mut view = inspect(serde_json::to_vec(&body)?.as_slice(), preview)?;
    let token = view.as_object_mut().and_then(|object| object.remove("previewToken")).filter(Value::is_string);
    view["status"] = json!("preview");
    view["id"] = json!(id);
    view["canApply"] = json!(token.is_some());
    if !preview {
        view["currentHomeGameIds"] = Value::Null;
        view["currentHomeGameSelected"] = Value::Null;
    }
    // 恢复请求只供桌面通道单次转发；无法核验本机或处于救援模式时没有写入凭据。
    let confirmation = token.map(|token| {
        body["previewToken"] = token;
        body
    });
    Ok(json!({"value":view,"confirmation":confirmation}))
}

fn dispatch(action: &str, input: impl Read) -> io::Result<Value> {
    match action {
        "portable-select" => snapshot(input),
        "portable-save" => save(input),
        "portable-verify" | "portable-readonly" => verify(input, action == "portable-verify"),
        "portable-queue" => {
            restore(input)?;
            Ok(json!({"value":{"status":"queued"}}))
        }
        _ => Err(invalid_package()),
    }
}

pub(in crate::server::metadata) fn handle(action: &str, input: impl Read) -> io::Result<Value> {
    // 文件路径、恢复码和外部正文不得出现在桌面错误日志中。
    dispatch(action, input).map_err(|_| invalid_package())
}
