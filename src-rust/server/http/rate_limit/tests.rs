//! 两个独立连接模拟组件和运维助手，
//! 同时验证普通权限拒绝不会触发退避。

use super::*;
use crate::server::database::Database;

fn response(status: u16, body: &str) -> Response<Body> {
    Response::builder().status(status).body(Body::builder().data(body.as_bytes().to_vec())).unwrap()
}

#[test]
fn permission_denial_and_secondary_limit_have_distinct_deadlines() {
    // GitHub 对还有剩余额度的访问拒绝也会返回常规配额头。
    let mut denied = response(403, r#"{"message":"Resource not accessible"}"#);
    denied.headers_mut().insert("x-ratelimit-reset", HeaderValue::from_static("4000"));
    denied.headers_mut().insert("x-ratelimit-remaining", HeaderValue::from_static("20"));
    assert_eq!(deadline(&mut denied, 1000), None);
    // 主限流采用重置时刻，次级限流在缺少响应头时至少等待一分钟。
    denied.headers_mut().insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
    assert_eq!(deadline(&mut denied, 1000), Some(4000));
    let mut secondary = response(403, r#"{"message":"You have exceeded a secondary rate limit."}"#);
    assert_eq!(deadline(&mut secondary, 1000), Some(1060));
    assert_eq!(retry_time("Thu, 01 Jan 1970 01:00:00 GMT", 1000), Some(3600));
}

#[test]
fn separate_clients_wait_until_the_saved_deadline() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("profiles.db");
    let caller = Database::open_at(&path)?;
    let other = Database::open_at(&path)?;
    let anonymous = key(None);
    let mut calls = 0;
    let mut call = |db: &Connection| -> io::Result<()> {
        check(db, &anonymous)?;
        calls += 1;
        let mut limited = response(429, "");
        limited.headers_mut().insert("retry-after", HeaderValue::from_static("120"));
        observe(db, &anonymous, &mut limited)
    };
    // 第二个助手读取第一个助手登记的时间，
    // 过期后才会恢复实际请求。
    assert!(call(caller.read_connection()?).unwrap_err().to_string().contains("HTTP 429"));
    assert!(call(other.read_connection()?).is_err());
    // 同机切换到令牌身份不继承匿名身份的重试时间。
    let auth = HeaderValue::from_static("Bearer fixture");
    check(other.read_connection()?, &key(Some(&auth)))?;
    let updated = other.read_connection()?.execute("UPDATE cache SET expires_at=unixepoch()", [])?;
    assert_eq!(updated, 1);
    assert!(call(other.read_connection()?).is_err());
    assert_eq!(calls, 2);
    Ok(())
}
