//! 生成程序版本，内嵌数据库迁移与本机构建工具支持的异位数 Vulkan 探针。

use std::{env, io, path::Path, process::Command};

#[path = "build/database_migrations.rs"]
mod database_migrations;
#[path = "build/download_limits.rs"]
mod download_limits;
#[path = "build/release/mod.rs"]
mod release;

fn main() -> io::Result<()> {
    let out = env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("缺少 Cargo 构建目录"))?;
    let out = Path::new(&out);
    let root = Path::new(".");
    let profile = env::var("PROFILE");
    let tag = env::var_os("SSMT4_RELEASE_TAG");
    let mode = database_migrations::Mode::from_build(profile.as_deref() == Ok("debug"), tag.is_some());
    database_migrations::emit(root, out, mode)?;
    // 下载助手启动时不能依赖源码目录；缺少规则应在打包前报错。
    download_limits::emit(out)?;
    // 只让发布构建依赖资源仓库，开发和测试从未检出资源的工作区也能编译。
    if profile.as_deref() == Ok("release") {
        release::emit(root, out, tag.as_deref())?;
    } else {
        // 非发布配置也必须在标签变化时重新生成迁移清单。
        println!("cargo:rerun-if-env-changed=SSMT4_RELEASE_TAG");
        println!("cargo:rustc-env=SSMT4_VERSION=0.0.0-dev");
    }
    build_vulkan_probe(out);
    Ok(())
}

/// multilib 和 Vulkan 开发头文件只用于构建可选探针，运行时不依赖编译器。
fn build_vulkan_probe(out: &Path) {
    const SOURCE: &str = "src-rust/server/system/vulkan/probe.c";
    println!("cargo:rerun-if-changed={SOURCE}");
    println!("cargo:rustc-check-cfg=cfg(bundled_vulkan_probe)");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let width = env::var("CARGO_CFG_TARGET_POINTER_WIDTH").unwrap_or_default();
    let mode = match (arch.as_str(), width.as_str()) {
        ("x86_64", "64") => "-m32",
        ("x86", "32") => "-m64",
        _ => return,
    };
    // 用 dlopen 延迟加载：打包机生成异位数程序时无需安装对应位数的显卡驱动。
    let result = Command::new("cc").args([mode, "-std=c11", "-Os", SOURCE, "-ldl", "-o"]).arg(out.join("vulkan-compat-probe")).output();
    if result.is_ok_and(|output| output.status.success()) {
        println!("cargo:rustc-cfg=bundled_vulkan_probe");
    } else {
        println!("cargo:warning=未构建可选的 {mode} Vulkan 探针；相应位数显示为未验证");
    }
}
