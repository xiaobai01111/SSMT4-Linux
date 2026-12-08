//! 对照启动模式、事件别名和可信命名空间。

use super::*;
use profile::registry;
use std::{ffi::OsString, io};

#[test]
fn actual_development_command_sets_threshold_for_every_nonfrontend_source() -> io::Result<()> {
    for (mode, debug) in [("desktop", false), ("dev", true)] {
        let (policy, args) = Policy::parse([mode, "cargo", "run"].map(OsString::from))?;
        assert_eq!(args, [mode, "cargo", "run"]);
        // 开发态开关只影响宿主和外部进程，不能扩大前端输出。
        for source in [Source::Rust, Source::External, Source::System, Source::Electron] {
            assert_eq!(policy.enabled(source, Level::Debug), debug);
            assert!(policy.enabled(source, Level::Info));
        }
        assert!(policy.enabled(Source::Nuxt, Level::Info));
        assert!(!policy.enabled(Source::Nuxt, Level::Debug));
        assert!(policy.enabled(Source::Nuxt, Level::Warning));
        assert!(policy.enabled(Source::Nuxt, Level::Critical));
    }
    Ok(())
}

#[test]
fn upstream_level_names_are_normalized_at_output() {
    // 私有解析器可以识别原生别名，对外始终只显示四个等级。
    // 未声明原生等级属于信息，不因使用 stderr 而成为错误。
    for (raw, output) in
        [("warn", "WARNING"), ("fixme", "DEBUG"), ("Trace", "DEBUG"), ("critical", "ERROR"), ("vendor", "INFO"), ("err", "ERROR")]
    {
        assert_eq!(Level::from_native(raw).unified().as_str(), output);
    }
}

// 来源注册只接受同一来源树的目标，Rust 门面仍可用双冒号。
#[test]
fn registry_accepts_trusted_children() -> io::Result<()> {
    let sources = registry();
    sources.register("core.plugin.registry_test", Source::Rust)?;
    assert!(sources.register("runtime.wine", Source::Nuxt).is_err());
    assert!(sources.register("frontend..router", Source::Nuxt).is_err());
    assert!(sources.register("core.plugin.ghp_abcdefghijklmnop", Source::Rust).is_err());
    let mut item = Event::unlocated(Level::Info, ("unmapped", "started"), "已启动");
    item.target = Some("core::plugin::registry_test".into());
    assert_eq!(sources.resolve(Source::Rust, &item), "core.plugin.registry_test");
    assert!(sources.targets().iter().any(|name| name == "core.plugin.registry_test"));
    Ok(())
}

// 前端不能冒充其他来源，未验证的后缀最多保留已知父来源。
#[test]
fn registry_projects_unknown_and_cross_source_targets() {
    let mut item = Event::unlocated(Level::Info, ("unmapped", "started"), "已启动");
    item.target = Some("core.download".into());
    assert_eq!(registry().resolve(Source::Nuxt, &item), "frontend");
    assert_eq!(registry().resolve(Source::External, &item), "application.native");
    item.target = Some("runtime.wine.unverified.detail".into());
    assert_eq!(registry().resolve(Source::External, &item), "runtime.wine");
}
