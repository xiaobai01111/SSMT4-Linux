//! 这些夹具只用虚构的来源和值，测试拒绝路径不会访问真实用户档案。
use super::{
    identity::{FILE_ORIGIN, Origin},
    payload::validate,
};
use serde_json::json;
use std::io;

#[test]
fn browser_roles_never_choose_a_path_or_share_origins() -> io::Result<()> {
    assert!(Origin::new("http://user:pass@127.0.0.1:3000").is_err());
    assert!(Origin::new("http://127.0.0.1:3000/path").is_err());
    let local = Origin::new("http://127.0.0.1:3000")?;
    let file = Origin::new(FILE_ORIGIN)?;
    // 同一个角色在两种来源里必须有不同的索引键。
    assert_ne!(file.key("bookmarks")?, local.key("bookmarks")?);
    assert!(file.key("draft:game:../../outside").is_err());
    Ok(())
}

#[test]
fn browser_payloads_exclude_invalid_and_private_fields() {
    // 地址中的签入参数和命令行的密钥均不能归档。
    let bookmark = json!({"formatVersion":1,"links":[{"id":1,"name":"x","url":"https://example.test/?token=secret"}]});
    assert!(validate("bookmarks", &bookmark).is_err());
    assert!(validate("mod-preferences", &json!({"formatVersion":1,"preferences":{}})).is_err());
    let secret = json!({"formatVersion":1,"draft":{"launch":{"args":"--token secret"}}});
    assert!(validate("draft:preview", &secret).is_err());
    // 字段角色可以提示重新配置，但不会把真实值或占位符写回。
    for mode in ["dx11", "dx12", "zzmidx12", "wwmi-dx12"] {
        let draft = json!({
            "formatVersion": 1,
            "draft": {"launch":{"args":"--quiet","migotoMode":mode},"runtime":{"proton":{"fsync":false}}},
            "needsConfiguration": ["environment"]
        });
        assert!(validate("draft:preview", &draft).is_ok());
    }
    // 状态协议不能作为运行模式，错误形状也不得在恢复时默认回落。
    for mode in [json!("efmi-vulkan"), json!("wwmi-dx12-rt"), json!(""), json!(null), json!(["dx11"]), json!({"dx11":null})] {
        let invalid_mode = json!({"formatVersion":1,"draft":{"launch":{"migotoMode":mode}}});
        assert!(validate("draft:preview", &invalid_mode).is_err());
    }
}

#[test]
fn bookmarks_keep_url_uniqueness_and_original_ids() {
    // 跳号可合法来自删除；不能重新编号或折叠重复地址以通过校验。
    let first = json!({"id": 1, "name": "One", "url": "https://example.test/"});
    let last = json!({"id": 8, "name": "Two", "url": "https://example.test/next"});
    let duplicate_url = json!({"id": 8, "name": "Two", "url": "https://example.test/"});
    let ordered = json!({"formatVersion": 1, "links": [&first, &last]});
    let reversed = json!({"formatVersion": 1, "links": [&last, &first]});
    let duplicate = json!({"formatVersion": 1, "links": [first, duplicate_url]});
    assert!(validate("bookmarks", &ordered).is_ok());
    assert!(validate("bookmarks", &reversed).is_err());
    assert!(validate("bookmarks", &duplicate).is_err());
}
