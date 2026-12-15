//! 请求和响应均走真实的媒体助手入口，测试文件仅在临时目录存在。
use super::*;

#[test]
fn accepts_only_local_absolute_media_paths() {
    let address = format!("{PREFIX}path=%2Ftmp%2F%E5%9B%BE+%23%25.mp4");
    assert_eq!(local_path(&address), Some(PathBuf::from("/tmp/图 #%.mp4")));
    // 路径解码后再判断根目录，不能把远端、相对路径或 NUL 交给文件系统。
    for path in ["", "relative.mp4", "%2F%2Fserver/file", "/game%00.png"] {
        assert!(local_path(&format!("{PREFIX}path={path}")).is_none());
    }
    assert!(local_path("ssmt4-game-media://other/?path=/file").is_none());
    assert_eq!(content_type(Path::new("clip.mOv")), "video/quicktime");
    assert_eq!(content_type(Path::new("unknown")), "application/octet-stream");
}

#[test]
fn clips_ranges_and_rejects_empty_or_multiple_parts() {
    assert_eq!(span("bytes=2-4", 6), Some(2..5));
    assert_eq!(span("bytes=4-", 6), Some(4..6));
    assert_eq!(span("bytes=-50", 6), Some(0..6));
    // 即使指定末端超出 u64，仍可从有效起点传到文件尾。
    assert_eq!(span("BYTES=2-999999999999999999999", 6), Some(2..6));
    assert_eq!(span("", 0), Some(0..0));
    assert_eq!(span("bytes=0-", 0), None);
    for range in ["bytes=6-", "bytes=-0", "bytes=-", "bytes=3-2", "bytes=+1-2", "bytes=0-1,3-4", "other=0-1"] {
        assert_eq!(span(range, 6), None, "{range}");
    }
}

#[test]
fn validates_the_same_request_budget_when_called_directly() {
    // 直接调用不能绕开参数白名单或注入除协议外的字段。
    assert!(ui_game_media(&["/tmp".into()], io::empty(), io::sink()).is_err());
    assert!(ui_game_media(&[], &vec![b' '; MEDIA_REQUEST_LIMIT + 1][..], io::sink()).is_err());
    let injected = br#"{"url":"ssmt4-game-media://local/?path=/tmp","method":"GET","file":"/elsewhere"}"#;
    assert!(ui_game_media(&[], &injected[..], io::sink()).is_err());
}

#[test]
fn disappearing_bytes_do_not_count_as_a_complete_stream() -> io::Result<()> {
    // 实际文件长度比先前得到的区间短，交付时必须报错。
    let file = tempfile::tempfile()?;
    let error = send(file, 0..1, &mut io::sink()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    Ok(())
}
