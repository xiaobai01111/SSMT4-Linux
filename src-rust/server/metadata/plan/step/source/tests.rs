//! 使用最小旧读取器验证降版保护，不以当前程序的序列化结果代替兼容性断言。
use super::*;

#[test]
fn receipt_and_database_sources_fail_closed_for_old_or_unknown_versions() -> io::Result<()> {
    #[derive(Deserialize)]
    struct OldSource {
        generation: i64,
    }

    let mut source = Source::from_json(r#"{"value":null,"witness":null,"reason":null,"head":null,"generation":0}"#)?;
    let legacy = source.to_json()?;
    assert_eq!(serde_json::from_str::<OldSource>(&legacy)?.generation, 0);

    // 旧计划能用普通前态，但不能在不核对整组时接受回执。
    source.receipt_group = Some("a".repeat(64));
    source.keep = true;
    let grouped = source.to_json()?;
    assert!(serde_json::from_str::<OldSource>(&grouped).is_err());
    assert!(Source::from_json(&grouped)? == source);
    assert!(Source::from_json(&grouped.replacen("\"receiptV1\"", "\"receiptV2\"", 1)).is_err());
    assert!(Source::from_json(&serde_json::to_string(&source)?).is_err());

    // 数据库版本优先保留同一组的回执授权。
    source.database = Some(Database { file: Some((1, 2)), birth: None, head: None, commit: None });
    let database = source.to_json()?;
    assert!(serde_json::from_str::<OldSource>(&database).is_err());
    // 当前宿主仍要读回合法组合，不因拒绝旧宿主而丢弃已有计划。
    assert!(Source::from_json(&database)? == source);
    assert!(Source::from_json(&database.replacen("\"databaseV1\"", "\"databaseV2\"", 1)).is_err());
    assert!(Source::from_json(&serde_json::to_string(&source)?).is_err());
    Ok(())
}

#[test]
fn previous_sources_fail_closed_for_old_or_unknown_versions() -> io::Result<()> {
    #[derive(Deserialize)]
    struct OldSource {
        #[serde(rename = "generation")]
        _generation: i64,
    }

    let mut source = Source::from_json(r#"{"value":null,"witness":null,"reason":null,"head":null,"generation":2}"#)?;
    assert_eq!(serde_json::from_str::<OldSource>(&source.to_json()?)?._generation, 2);
    // 上一代不能被旧宿主解释为普通待写的业务值。
    source.previous = Some(Previous { report: "r".repeat(64), target: "a".repeat(64), fault: "b".repeat(64), witness: "c".repeat(64) });
    let encoded = source.to_json()?;
    assert!(serde_json::from_str::<OldSource>(&encoded).is_err());
    assert!(Source::from_json(&encoded)? == source);
    assert!(Source::from_json(&encoded.replacen("\"previousV1\"", "\"previousV2\"", 1)).is_err());
    assert!(Source::from_json(&serde_json::to_string(&source)?).is_err());
    Ok(())
}
