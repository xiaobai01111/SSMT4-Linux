//! 识别旧版活动指针，保留原件供重新签发和恢复。

use crate::server::filesystem::{UserDirs, open_existing, open_local_file};
use std::io;

pub(super) fn legacy_marker() -> io::Result<bool> {
    let path = UserDirs::current()?.data_dir().join("resource");
    let root = match open_existing(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    // 只检测旧固定文件的存在；其 JSON 或指针内容不参与任何运行选择。
    let marker = open_local_file(&root, "runtime.current".as_ref(), |_| Ok(()))?;
    Ok(marker.is_some())
}
