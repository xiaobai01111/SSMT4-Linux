//! 单独构造第二条授权，不能把未批准的测试附件写进随包发行表。

use super::*;

fn fixture(version: &str, (size, installer, runtime): (u64, u8, u8)) -> String {
    let installer = crate::checksum::hex([installer; 32]);
    let runtime = crate::checksum::hex([runtime; 32]);
    format!(
        r#"
[[reshade_releases]]
version = "{version}"
size = {size}
sha256 = "{installer}"
published_at = "2025-06-18T08:06:04Z"
[reshade_releases.direct]
url = "https://test.invalid/archive-{version}.exe"
runtime_sha256 = "{runtime}"
"#
    )
}

#[test]
fn independent_approvals_bind_a_complete_version_even_for_cached_libraries() -> anyhow::Result<()> {
    let first = fixture("1.0.0", (24, 1, 2));
    let second = fixture("2.0.0", (36, 3, 4));
    let approvals = toml::from_str(&format!("sources=[]\n{first}{second}"))?;
    let old = ("1.0.0", 24, &[1; 32]);
    let new = ("2.0.0", 36, &[3; 32]);
    let route = ("https://test.invalid/archive-2.0.0.exe", &[4; 32]);
    // 旧安装回执不带 DLL 摘要，只能用同一版本的安装器身份取回。
    assert_eq!(reshade_installer(&approvals, old)?.runtime_sha256, [2; 32]);
    match_reshade(&approvals, route, new)?;
    assert!(match_reshade(&approvals, route, old).is_err());
    for identity in [("2.0.0", 36, &[1; 32]), ("2.0.0", 24, &[3; 32]), ("3.0.0", 36, &[3; 32])] {
        assert!(match_reshade(&approvals, route, identity).is_err());
    }
    // 新版本不能单独沿用旧 DLL、旧 URL 或另一个安装器。
    assert!(match_reshade(&approvals, (route.0, &[2; 32]), new).is_err());
    assert!(match_reshade(&approvals, ("https://test.invalid/archive-1.0.0.exe", route.1), new).is_err());
    // 受信表误登记相同版本时，不因首行匹配就忽略后续歧义。
    let duplicate = toml::from_str(&format!("sources=[]\n{second}{second}"))?;
    assert!(match_reshade(&duplicate, route, new).is_err());
    // 这份夹具在隔离授权下有效，正式随包授权拒绝同一份声明。
    assert!(official_reshade(route, new).is_err());
    Ok(())
}
