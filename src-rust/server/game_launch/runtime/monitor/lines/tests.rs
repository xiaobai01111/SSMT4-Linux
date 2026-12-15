//! 各组件只按可证实的标头归类，保留显示原文和自报的原始等级。
mod proton;
mod stream;

use super::*;
use serde_json::json;

fn record(text: &str) -> Value {
    native::event(text, "application.stderr").unwrap()
}

#[test]
fn recognizes_explicit_headers_and_preserves_native_severity() {
    // 普通 stderr 可包含第三方的任何等级，也可能完全没有等级。
    // 负例涵盖错误的着色器阶段，以及合法哈希后拼接的多余文本。
    let cases = [
        ("ordinary text", "application.stderr", "UNKNOWN"),
        ("00af:fixme:seh:unsupported", "runtime.wine.seh", "DEBUG"),
        ("13.123:001c:00af:info:nvapi64:adapter present", "graphics.dxvk.nvapi", "INFO"),
        ("  0.003:00f1:00aa:warn:vkd3d-proton:work", "graphics.vkd3d", "WARN"),
        ("0:00:00.123456789 27 0xabcd FIXME decoder missing implementation", "runtime.gstreamer", "DEBUG"),
        ("Proton: Error: unable to use parent for game drive, path", "runtime.proton", "ERROR"),
        ("Proton: Warning: recoverable condition", "runtime.proton", "WARN"),
        ("Proton: ordinary progress", "runtime.proton", "UNKNOWN"),
        ("Validation Error: VUID-VkBuffer-x", "graphics.vulkan.validation", "ERROR"),
        ("debug: shader cache ready", "application.stderr", "DEBUG"),
        ("debug: Compiling shader custom.49bdd3dfa076d2b9990574659cc40dee", "application.stderr", "DEBUG"),
        ("debug: Compiling shader cs.49bdd3dfa076d2b9990574659cc40dee extra", "application.stderr", "DEBUG"),
    ];
    for (line, module, level) in cases {
        let event = record(line);
        assert_eq!(event["module"], module, "{line}");
        assert_eq!(event["level"], level, "{line}");
        assert_eq!(event["message"], line);
    }
    // Windows 线程号保持十六进制，GStreamer 的 PID 使用十进制数字。
    let wine = record("00af:fixme:seh:unsupported");
    assert_eq!(wine["nativeLevel"], "fixme");
    assert_eq!(wine["channel"], "seh");
    assert_eq!(wine["fields"]["wineThreadId"], "00af");
    assert_eq!(record(cases[4].0)["fields"]["emittingPid"], 27);
}

#[test]
fn requires_shader_stage_and_hash_and_keeps_loader_annotations() {
    // 三种受支持的阶段均应识别，并保留原始哈希。
    for stage in ["cs", "fs", "vs"] {
        let line = format!("debug: Compiling shader {stage}.19bdd3dfa076d2b9990574659cc40dee");
        let event = record(&line);
        assert_eq!(event["module"], "graphics.dxvk");
        assert_eq!(event["level"], "DEBUG");
        assert_eq!(event["message"], line);
    }
    // 附注和 DLL 路径原样显示，不能作为组件版本证据。
    let loader =
        r#"[Vulkan Loader] INFO: Found ICD manifest file /usr/share/vulkan/icd.d/radeon.json, version "1.0.0"; ignoring duplicate"#;
    let dll = r"info: DXVK: loading Z:\game\token_cache.dll";
    for (line, module) in [(loader, "graphics.vulkan.loader"), (dll, "graphics.dxvk")] {
        let event = record(line);
        assert_eq!(event["module"], module);
        assert_eq!(event["message"], line);
        assert!(event.pointer("/fields/reportedVersion").is_none());
    }
}

#[test]
fn versions_builds_and_initialization_are_distinct_evidence() {
    // 版本信息不能作为设备已创建的依据。
    let dxvk = record("info:  DXVK: v3.1.1");
    assert_eq!(dxvk["fields"]["reportedVersion"], "3.1.1");
    assert!(dxvk.pointer("/fields/initializationObserved").is_none());
    let dxvk_init = record("info:  D3D11InternalCreateDevice: Using feature level 11_0");
    assert_eq!(dxvk_init["fields"]["initializationObserved"], true);
    // 本例同时验证进程号、线程号与完整的函数前缀。
    let vkd3d = record("  0.003:00f1:00aa:info:vkd3d-proton:vkd3d_get_vk_version: vkd3d-proton - applicationVersion: 2.14.1.");
    assert_eq!(
        vkd3d["fields"],
        json!({
            "wineProcessId":"00f1", "wineThreadId":"00aa", "stream":"application.stderr",
            "reportedComponent":"VKD3D-Proton", "reportedVersion":"2.14.1",
        })
    );
    // 带脏树标记的构建哈希不属于语义版本，也不能证明初始化。
    let build = record("00af:info:vkd3d_instance_init: vkd3d-proton - build: abcde0123456789+.");
    assert_eq!(build["fields"]["reportedBuild"], "abcde0123456789+");
    assert!(build.pointer("/fields/reportedVersion").is_none());
    assert!(build.pointer("/fields/initializationObserved").is_none());
    let init = record("00af:info:d3d12_device_caps_init_shader_model: Enabling support for SM 6.6.");
    assert_eq!(init["fields"]["initializationObserved"], true);
    assert!(init.pointer("/fields/reportedVersion").is_none());
    assert!(record("vkd3d-proton - applicationVersion: 9.9.9.").pointer("/fields/reportedVersion").is_none());
    // 结构化信息仅给出厂商，可见正文仍保留完整型号。
    let adapter = record("info: NVIDIA GeForce RTX 4070:");
    assert_eq!(adapter["message"], "info: NVIDIA GeForce RTX 4070:");
    assert_eq!(adapter["fields"]["reportedAdapter"], "NVIDIA");
}

#[test]
fn preserves_descriptions_and_differentiates_fault_codes() {
    // 单纯提及错误码不应触发图形设备故障。
    assert_eq!(record("info: handling VK_ERROR_DEVICE_LOST")["event"], "output");
    for (message, module, event, code) in [
        ("err: DxvkDevice: submission failed: VK_ERROR_DEVICE_LOST", "graphics.gpu.device", "device_lost_reported", "VK_ERROR_DEVICE_LOST"),
        ("wine: Unhandled page fault on read access to 0000000000000028", "application.crash", "runtime_crash", "WINE_UNHANDLED_EXCEPTION"),
    ] {
        let value = record(message);
        assert_eq!(value["message"], message);
        assert_eq!(value["module"], module);
        assert_eq!(value["event"], event);
        assert_eq!(value["code"], code);
        assert_eq!(value["fields"]["stream"], "application.stderr");
    }
}

#[test]
fn declared_channel_and_marker_classify_new_components() -> std::io::Result<()> {
    use super::policy::{Pattern, Tagged};

    let mut rules = policy::load()?;
    rules.windows.channels.insert("sample_channel".into(), "runtime.sample.channel".into());
    rules.plain.targets.push(Tagged {
        module: "graphics.sample".into(),
        pattern: Pattern::try_from(r"^info: sample device ready$".to_owned()).map_err(std::io::Error::other)?,
        initialization: true,
    });
    // 新频道和初始化标头经过同一分类器，未知文本不会带出组件证据。
    let channel = native::classify("00af:warn:sample_channel:started", "application.stderr", &rules).expect("频道日志");
    assert_eq!(channel["module"], "runtime.sample.channel");
    assert_eq!(channel["channel"], "sample_channel");
    let device = native::classify("info: sample device ready", "application.stdout", &rules).expect("初始化日志");
    assert_eq!(device["module"], "graphics.sample");
    assert_eq!(device["fields"]["initializationObserved"], true);
    let incidental = native::classify("info: previous sample device ready?", "application.stdout", &rules).expect("普通日志");
    assert!(incidental["fields"]["initializationObserved"].is_null());
    Ok(())
}
