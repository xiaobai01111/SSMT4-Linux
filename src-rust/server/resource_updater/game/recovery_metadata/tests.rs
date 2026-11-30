//! 利用已有交付摘要测试原字节还原，不生成新的交付凭据。

use super::*;
use proof::safe_config_encoding;
use std::fs;

#[test]
fn exact_metadata_restore_does_not_create_new_delivery_proofs() -> io::Result<()> {
    let fixture = tempfile::tempdir()?;
    let path = fixture.path();
    fs::create_dir(path.join("manifests"))?;
    // 保留非规范空白和注释，防止测试只证明 JSON/TOML 字段等价。
    let config = b"# Published selection\nid='demo'\ntype='game'\ngame='Demo'\nversion=4\n[entrypoints]\nicon='icon.png'\ncatalog='manifests/index.json'\n";
    let catalog = b"{\n  \"gameId\": \"demo\",\n  \"releases\": [],\n  \"schema\": 2,\n  \"type\": \"game-install\"\n}\n";
    let icon = b"\x89PNG\r\n\x1a\nprotected-media";
    let entries: [(&str, &[u8]); 3] = [(CONFIG, config), (CATALOG, catalog), ("icon.png", icon)];
    let files: Vec<_> = entries.iter().map(|(path, bytes)| json!({"path":path,"sha256":model::digest(bytes),"size":bytes.len()})).collect();
    let mut descriptor = serde_json::to_vec_pretty(&json!({"schema":1,"type":"game","id":"demo","files":files}))?;
    descriptor.push(b'\n');
    // 交付正文先发布，交付单最后写入，模拟已有的本机包。
    let folder = File::open(path)?;
    for (name, bytes) in entries {
        files::write_data(&folder, name, bytes)?;
    }
    files::write_data(&folder, DESCRIPTOR, &descriptor)?;
    let (_, value) = observe(&folder, "Demo")?.unwrap();
    let item = Item { kind: "local-game-package".into(), key: "demo".into(), value };
    // 人为移除元数据，图片仍留在本地，恢复必须继续用原图证明包归属。
    for name in [CONFIG, CATALOG, DESCRIPTOR] {
        fs::remove_file(path.join(name))?;
    }
    let restored = changes(&folder, &item)?;
    assert_eq!(restored[CONFIG].as_deref(), Some(config.as_slice()));
    assert_eq!(restored[CATALOG].as_deref(), Some(catalog.as_slice()));
    assert_eq!(restored[DESCRIPTOR].as_deref(), Some(descriptor.as_slice()));
    // 只包含恢复协议允许的文件，且认证注释不会作为原编码归档。
    assert!(!restored.contains_key("icon.png"));
    assert!(!safe_config_encoding("type = 'game' # token=secret"));
    Ok(())
}
