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
    let release_tag = env::var_os("SSMT4_RELEASE_TAG");
    let local_tag = env::var_os("SSMT4_LOCAL_PACKAGE_TAG");
    // 两种标签都要求先清理开发迁移，即使当前配置不读取发布元数据。
    println!("cargo:rerun-if-env-changed=SSMT4_RELEASE_TAG");
    println!("cargo:rerun-if-env-changed=SSMT4_LOCAL_PACKAGE_TAG");
    let tagged = release_tag.is_some() || local_tag.is_some();
    let mode = database_migrations::Mode::from_build(profile.as_deref() == Ok("debug"), tagged);
    database_migrations::emit(root, out, mode)?;
    // 下载助手启动时不能依赖源码目录；缺少规则应在打包前报错。
    download_limits::emit(out)?;
    // 开发和测试不读取资源清单，从未检出资源的工作区也能编译。
    if profile.as_deref() == Ok("release") {
        release::read_release(root, release_tag.as_deref(), local_tag.as_deref())?.emit(out)?;
    } else {
        println!("cargo:rustc-env=SSMT4_VERSION=0.0.0-dev");
    }
    // 构建号与版本比较分开编入程序；运行时查询不读工作树、用户数据或系统标识。
    if !Command::new("bash").arg("scripts/build/linux/common/build-fingerprint.sh").status()?.success() {
        return Err(io::Error::other("无法计算本次构建的指纹"));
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
