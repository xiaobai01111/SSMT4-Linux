//! EGL 只绑定外层提供的显示连接；
//! Wayland 和 X11 共用上下文的创建与释放顺序。

use super::{EGL_LIBRARY, Report, current_report};
use khronos_egl as egl;
use libloading::os::unix::{Library, RTLD_NOW};
use std::{ffi::c_void, ptr::NonNull};
use wayland_client::Connection;
use wayland_egl::WlEglSurface;

/// X11 像素缓冲仍属于已验证的 X Display；
/// 不使用 EGL_DEFAULT_DISPLAY 或无头平台。
pub(super) enum Target<'a> {
    Wayland(&'a Connection, &'a WlEglSurface),
    X11(NonNull<c_void>),
}

impl Target<'_> {
    fn platform(&self) -> (egl::Enum, *mut c_void, egl::Int, &'static str) {
        // 两个平台常量来自 EGL_KHR_platform_wayland / EGL_KHR_platform_x11。
        match self {
            Self::Wayland(conn, _) => (0x31D8, conn.backend().display_ptr().cast(), egl::WINDOW_BIT, "EGL / Wayland"),
            Self::X11(display) => (0x31D5, display.as_ptr(), egl::PBUFFER_BIT, "EGL / X11"),
        }
    }

    fn surface(&self, session: &Session<'_>, config: egl::Config) -> Option<egl::Surface> {
        let Session { api, display, .. } = session;
        match self {
            // SAFETY: wl_egl_window 和 wl_display 来自同一连接，且活到 EGL 查询结束。
            Self::Wayland(_, window) => {
                unsafe { api.create_platform_window_surface(*display, config, window.ptr().cast_mut(), &[egl::ATTRIB_NONE]) }.ok()
            }
            Self::X11(_) => api.create_pbuffer_surface(*display, config, &[egl::WIDTH, 1, egl::HEIGHT, 1, egl::NONE]).ok(),
        }
    }

    pub(super) fn probe(&self, api: &egl::DynamicInstance) -> Option<Report> {
        let (platform, native, surface_type, via) = self.platform();
        // SAFETY: 仅取得 api 已加载的 EGL 库引用；不可重新加载或改用另一份库。
        let flags = RTLD_NOW | libc::RTLD_NOLOAD;
        let library = unsafe { Library::open(Some(EGL_LIBRARY), flags) }.ok()?;
        let display = platform_display(&library, platform, native)?;
        let mut session = Session::initialize(api, display)?;
        api.bind_api(egl::OPENGL_API).ok()?;
        let attributes = [egl::SURFACE_TYPE, surface_type, egl::RENDERABLE_TYPE, egl::OPENGL_BIT, egl::NONE];
        let config = api.choose_first_config(session.display, &attributes).ok()??;
        session.surface = Some(self.surface(&session, config)?);
        session.context = Some(session.context_for(config)?);
        api.make_current(session.display, session.surface, session.surface, session.context).ok()?;
        current_report(&library, via)
    }
}

struct Session<'a> {
    api: &'a egl::DynamicInstance,
    display: egl::Display,
    surface: Option<egl::Surface>,
    context: Option<egl::Context>,
}

/// EGL 允许未匹配到显示时返回 NO_DISPLAY 而不设置错误码，不能对 eglGetError 解包。
fn platform_display(library: &Library, platform: egl::Enum, native: *mut c_void) -> Option<egl::Display> {
    type GetDisplay = unsafe extern "system" fn(egl::Enum, *mut c_void, *const egl::Attrib) -> egl::EGLDisplay;
    // SAFETY: 入口的签名与 EGL 1.5 一致，且所属库覆盖调用。
    let get = unsafe { library.get::<GetDisplay>(c"eglGetPlatformDisplay") }.ok()?;
    // SAFETY: Target 提供对应平台的有效显示；空属性表表示使用默认值。
    let raw = NonNull::new(unsafe { get(platform, native, std::ptr::null()) })?;
    // SAFETY: 非空结果为同一 EGL 库返回的有效显示句柄。
    Some(unsafe { egl::Display::from_ptr(raw.as_ptr()) })
}

impl<'a> Session<'a> {
    fn initialize(api: &'a egl::DynamicInstance, display: egl::Display) -> Option<Self> {
        api.initialize(display).ok()?;
        // 初始化成功后立即接管，保证其后即使找不到配置或上下文也会终止 EGL。
        Some(Self { api, display, surface: None, context: None })
    }

    fn context_for(&self, config: egl::Config) -> Option<egl::Context> {
        // 优先取桌面核心配置；
        // 仅支持旧版兼容配置的驱动仍可报告自身真实版本。
        let core = [
            egl::CONTEXT_MAJOR_VERSION,
            3,
            egl::CONTEXT_MINOR_VERSION,
            2,
            egl::CONTEXT_OPENGL_PROFILE_MASK,
            egl::CONTEXT_OPENGL_CORE_PROFILE_BIT,
            egl::NONE,
        ];
        self.api
            .create_context(self.display, config, None, &core)
            .or_else(|_| self.api.create_context(self.display, config, None, &[egl::NONE]))
            .ok()
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // 先解除线程绑定，再销毁已创建的对象；
        // 某次清理失败也要继续释放其余资源。
        if let Some(context) = self.context {
            let _ = self.api.make_current(self.display, None, None, None);
            let _ = self.api.destroy_context(self.display, context);
        }
        if let Some(surface) = self.surface {
            let _ = self.api.destroy_surface(self.display, surface);
        }
        let _ = self.api.terminate(self.display);
        let _ = self.api.release_thread();
    }
}
