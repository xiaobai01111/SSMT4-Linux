//! GLX 使用实际 DISPLAY 上的未映射窗口，旧 GLX 服务器也不必提供 EGL 或 pbuffer。

use super::{GetString, Report, describe};
use std::{
    ffi::{CString, OsString, c_int, c_void},
    mem,
    os::unix::ffi::OsStringExt,
    ptr::{self, NonNull},
    sync::atomic::{AtomicBool, Ordering},
};
use x11_dl::{glx, xlib};

type Handler = unsafe extern "C" fn(*mut xlib::Display, *mut xlib::XErrorEvent) -> c_int;
static X_ERROR: AtomicBool = AtomicBool::new(false);

// Xlib 默认会在异步协议错误时直接退出。
// 独立助手只开一个显示，错误屏障不会影响其他应用。
unsafe extern "C" fn record_error(_: *mut xlib::Display, _: *mut xlib::XErrorEvent) -> c_int {
    X_ERROR.store(true, Ordering::Relaxed);
    0
}

struct Display {
    x: xlib::Xlib,
    raw: NonNull<xlib::Display>,
    previous: Option<Handler>,
}

impl Display {
    fn open_named(name: OsString) -> Option<Self> {
        let name = CString::new(name.into_vec()).ok()?;
        let x = xlib::Xlib::open().ok()?;
        let raw = NonNull::new(unsafe { (x.XOpenDisplay)(name.as_ptr()) })?;
        // 本进程没有并行的 Xlib 使用者；
        // 保存回调，直到关闭连接后才恢复。
        let previous = unsafe { (x.XSetErrorHandler)(Some(record_error)) };
        Some(Self { x, raw, previous })
    }

    fn synchronized(&self) -> bool {
        // 创建窗口等请求是异步的；在决定是否可报告、是否改走 EGL 前先交付协议错误。
        unsafe { (self.x.XSync)(self.raw.as_ptr(), 0) };
        !X_ERROR.swap(false, Ordering::Relaxed)
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        unsafe {
            (self.x.XCloseDisplay)(self.raw.as_ptr());
            (self.x.XSetErrorHandler)(self.previous);
        }
    }
}

struct Drawable<'a> {
    display: &'a Display,
    gl: &'a glx::Glx,
    context: glx::GLXContext,
    window: xlib::Window,
    colormap: xlib::Colormap,
}

impl Drawable<'_> {
    fn attach(&mut self, visual: &mut xlib::XVisualInfo) -> Option<()> {
        let d = self.display.raw.as_ptr();
        let x = &self.display.x;
        // 上下文与窗口使用同一 Visual，边框不继承可能有不同颜色深度的根窗口。
        let root = unsafe { (x.XRootWindow)(d, visual.screen) };
        self.context = unsafe { (self.gl.glXCreateContext)(d, visual, ptr::null_mut(), 1) };
        NonNull::new(self.context)?;
        self.colormap = unsafe { (x.XCreateColormap)(d, root, visual.visual, xlib::AllocNone) };
        if self.colormap == 0 {
            return None;
        }
        let mut attrs: xlib::XSetWindowAttributes = unsafe { mem::zeroed() };
        attrs.colormap = self.colormap;
        // 不映射该窗口，既不请求窗口管理器装饰，也不会夺取焦点。
        let mask = xlib::CWColormap | xlib::CWBorderPixel;
        self.window =
            unsafe { (x.XCreateWindow)(d, root, 0, 0, 1, 1, 0, visual.depth, xlib::InputOutput as _, visual.visual, mask, &mut attrs) };
        (self.window != 0 && self.display.synchronized()).then_some(())
    }

    fn report(&self) -> Option<Report> {
        let d = self.display.raw.as_ptr();
        let bound = unsafe { (self.gl.glXMakeCurrent)(d, self.window, self.context) };
        if bound == 0 || !self.display.synchronized() {
            return None;
        }
        // 仅在 GLX 成功绑定桌面上下文后调用桌面 GL 入口，与 EGL 共用字段校验。
        let proc = unsafe { (self.gl.glXGetProcAddressARB)(c"glGetString".as_ptr().cast()) }?;
        describe(unsafe { mem::transmute::<unsafe extern "C" fn(), GetString>(proc) }, "GLX / X11")
    }
}

impl Drop for Drawable<'_> {
    fn drop(&mut self) {
        let d = self.display.raw.as_ptr();
        // 只回收已经取得的对象，错误处理器保持到所有销毁请求完成之后。
        unsafe {
            if !self.context.is_null() {
                (self.gl.glXMakeCurrent)(d, 0, ptr::null_mut());
                (self.gl.glXDestroyContext)(d, self.context);
            }
            if self.window != 0 {
                (self.display.x.XDestroyWindow)(d, self.window);
            }
            if self.colormap != 0 {
                (self.display.x.XFreeColormap)(d, self.colormap);
            }
        }
    }
}

fn glx(display: &Display) -> Option<Report> {
    let gl = glx::Glx::open().ok()?;
    let d = display.raw.as_ptr();
    // 使用 DISPLAY 指定的默认屏幕，而不是假定连接总使用 screen 0。
    let screen = unsafe { (display.x.XDefaultScreen)(d) };
    // 两种缓冲模式都可作查询；老式间接 GLX 也可以创建这种兼容桌面上下文。
    let mut attributes = [glx::GLX_RGBA, glx::GLX_DOUBLEBUFFER, 0];
    let choose = |attrs: &mut [c_int]| NonNull::new(unsafe { (gl.glXChooseVisual)(d, screen, attrs.as_mut_ptr()) });
    let mut visual = choose(&mut attributes).or_else(|| choose(&mut [glx::GLX_RGBA, 0]))?;
    let mut drawable = Drawable { display, gl: &gl, context: ptr::null_mut(), window: 0, colormap: 0 };
    let created = drawable.attach(unsafe { visual.as_mut() });
    // XFree 只释放查询得到的描述块，已创建的上下文及窗口不借用该块。
    unsafe { (display.x.XFree)(visual.as_ptr().cast()) };
    created?;
    drawable.report()
}

pub(super) fn probe(name: OsString, egl: impl FnOnce(NonNull<c_void>) -> Option<Report>) -> Option<Report> {
    let display = Display::open_named(name)?;
    let report = glx(&display);
    // GLX 缺失或失败只影响这条路径；
    // EGL/X11 必须使用同一个已经认证过的连接。
    if display.synchronized()
        && let Some(report) = report
    {
        return Some(report);
    }
    let fallback = egl(display.raw.cast());
    display.synchronized().then_some(fallback).flatten()
}
