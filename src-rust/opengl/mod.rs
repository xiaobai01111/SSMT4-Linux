//! 独立进程只查询已连接的桌面显示；不能用无头设备、EGL 或 OpenGL ES 的版本填报。

mod binding;
mod wayland;
mod x11;

use khronos_egl as egl;
use serde::Serialize;
use std::{
    cell::OnceCell,
    env,
    ffi::{CStr, OsString, c_char},
    io, mem,
};

#[derive(Serialize)]
struct Report {
    version: String,
    renderer: String,
    vendor: String,
    via: &'static str,
}

const EGL_LIBRARY: &str = "libEGL.so.1";

type GetString = unsafe extern "system" fn(u32) -> *const u8;
type EglProc = unsafe extern "system" fn();
type GetProcAddress = unsafe extern "system" fn(*const c_char) -> Option<EglProc>;

fn desktop_version(version: &str) -> bool {
    let Some((major, minor)) = version.split_once('.') else {
        return false;
    };
    !major.is_empty() && major.bytes().all(|c| c.is_ascii_digit()) && minor.starts_with(|c: char| c.is_ascii_digit())
}

/// 这些字符串属于当前上下文；在解绑和卸载驱动之前复制，缺一项就放弃本次结果。
fn describe(gl_get_string: GetString, via: &'static str) -> Option<Report> {
    let text = |key| {
        // SAFETY: 入口保持有效；生产调用方已在本线程绑定桌面 GL 上下文。
        let ptr = unsafe { gl_get_string(key) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: glGetString 的非空结果是当前上下文中有效的 NUL 结尾字符串。
        let value = unsafe { CStr::from_ptr(ptr.cast()) };
        let value = value.to_str().ok()?.trim();
        (!value.is_empty()).then(|| value.to_owned())
    };
    let version = text(0x1F02)?; // GL_VERSION
    // 桌面 GL_VERSION 按规范以数字起始；ES 和 WebGL 都有自己的文本前缀。
    desktop_version(&version).then_some(())?;
    Some(Report { version, renderer: text(0x1F01)?, vendor: text(0x1F00)?, via })
}

fn current_report(library: &libloading::os::unix::Library, via: &'static str) -> Option<Report> {
    // SAFETY: 这是当前 EGL 库的标准入口；返回类型必须能直接表示 C 的 NULL。
    let query = unsafe { library.get::<GetProcAddress>(c"eglGetProcAddress") }.ok().map(|symbol| *symbol);
    // SAFETY: EGL 库和已绑定到本线程的桌面 GL 上下文都活到报告完成。
    unsafe { report_gl(query, via, library_gl_report) }
}

/// query 若存在，须遵守 EGL 查询 ABI；GL 入口及其需要的上下文须覆盖报告调用。
unsafe fn report_gl(
    query: Option<GetProcAddress>,
    via: &'static str,
    fallback: impl FnOnce(&'static str) -> Option<Report>,
) -> Option<Report> {
    // SAFETY: query 按 EGL 契约接收 NUL 结尾名称，并可返回空入口。
    let Some(proc) = query.and_then(|query| unsafe { query(c"glGetString".as_ptr()) }) else {
        return fallback(via);
    };
    // SAFETY: eglGetProcAddress 擦除了签名；此处恢复查询的桌面 GL 入口的准确 ABI。
    let get = unsafe { mem::transmute::<EglProc, GetString>(proc) };
    describe(get, via)
}

fn library_gl_report(via: &'static str) -> Option<Report> {
    // 部分 EGL 实现不返回核心 GL 符号，此时仅使用固定桌面 GL 客户端库的分派入口。
    // SAFETY: 信任系统 libGL 的构造和析构；句柄覆盖 describe 内的所有调用。
    let library = unsafe { libloading::Library::new("libGL.so.1") }.ok()?;
    // SAFETY: 系统桌面 GL 库导出的 glGetString 与 GetString 的签名一致。
    let get = unsafe { library.get::<GetString>(c"glGetString") }.ok()?;
    describe(*get, via)
}

fn load_egl() -> Option<egl::DynamicInstance> {
    // SAFETY: 信任系统 libEGL 的构造和析构，以及已加载符号遵守 EGL ABI。
    unsafe { egl::DynamicInstance::<egl::EGL1_5>::load_required_from_filename(EGL_LIBRARY) }.ok()
}

fn snapshot() -> Option<Report> {
    // 空显示名不能交给驱动去选择隐式的默认连接。
    let [wayland, x11] = ["WAYLAND_DISPLAY", "DISPLAY"].map(|variable| env::var_os(variable).filter(|name| !name.is_empty()));
    // 仅 Wayland 或 GLX 失败的 X11 才加载 EGL，两种会话同时存在时共享加载结果。
    let loader = OnceCell::new();
    let egl = || loader.get_or_init(load_egl).as_ref();
    wayland
        .and_then(|name| wayland::probe(egl()?, name))
        .or_else(|| x11::probe(x11?, |display| binding::Target::X11(display).probe(egl()?)))
}

/// 唯一输出为一个 JSON 值，参数非法或管道关闭走既有 CLI 错误协议。
pub(super) fn reply(mut args: impl Iterator<Item = OsString>, out: impl io::Write) -> io::Result<()> {
    if args.next().is_some() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "ui-opengl 不接收参数"));
    }
    Ok(serde_json::to_writer(out, &snapshot())?)
}

#[cfg(test)]
mod tests {
    use super::{EglProc, GetString, describe, desktop_version, report_gl};
    use std::ffi::{CStr, c_char};

    extern "system" fn gl_string(key: u32) -> *const u8 {
        match key {
            0x1F02 => c"4.6".as_ptr().cast(),
            0x1F01 => c"测试渲染器".as_ptr().cast(),
            0x1F00 => c"测试厂商".as_ptr().cast(),
            _ => std::ptr::null(),
        }
    }

    unsafe extern "system" fn resolves_gl_string(name: *const c_char) -> Option<EglProc> {
        // SAFETY: report_gl 传入静态、以 NUL 结尾的名称。
        if unsafe { CStr::from_ptr(name) } != c"glGetString" {
            return None;
        }
        // SAFETY: 测试只擦除签名，report_gl 会在调用前恢复准确类型。
        Some(unsafe { std::mem::transmute::<GetString, EglProc>(gl_string) })
    }

    extern "system" fn missing_gl_string(_: *const c_char) -> Option<EglProc> {
        None
    }

    #[test]
    fn egl_prefers_the_resolved_gl_entry() {
        // SAFETY: 测试入口不需要 GL 上下文，只返回静态字符串。
        let report = unsafe { report_gl(Some(resolves_gl_string), "EGL", |_| panic!("不应回退")) }.expect("已解析的 GL 入口应该可用");
        assert_eq!(report.renderer, "测试渲染器");
        assert_eq!(report.via, "EGL");
    }

    #[test]
    fn egl_falls_back_when_the_gl_entry_is_null() {
        // SAFETY: 测试查询返回合法的空函数指针，回退入口只返回静态字符串。
        let report =
            unsafe { report_gl(Some(missing_gl_string), "EGL", |via| describe(gl_string, via)) }.expect("空入口不应跳过 GL 库回退");
        assert_eq!(report.version, "4.6");
    }

    #[test]
    fn version_requires_a_desktop_gl_prefix() {
        assert!(desktop_version("4.6 (Core Profile) Mesa 25.2.0"));
        assert!(desktop_version("2.1 NVIDIA 340.108"));
        // 即便驱动同时提供 ES 或 WebGL，这些版本也不能写进桌面 GL 报告。
        for other in ["OpenGL ES 3.2 Mesa", "WebGL 2.0", "EGL 1.5", "", "4.", "4.x", ".6"] {
            assert!(!desktop_version(other));
        }
    }
}
