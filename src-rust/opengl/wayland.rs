//! 连接当前 Wayland 合成器，保持底层显示和未映射的表面直到 EGL 完成查询。

use super::{Report, binding::Target};
use khronos_egl::DynamicInstance;
use std::{
    env,
    ffi::OsString,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::PathBuf,
    sync::{Arc, OnceLock},
};
use wayland_client::{
    Connection, Proxy,
    backend::{Backend, ObjectData, ObjectId, protocol::Message},
    delegate_noop,
    protocol::{wl_compositor::WlCompositor, wl_display, wl_registry, wl_surface::WlSurface},
};
use wayland_egl::WlEglSurface;

#[derive(Default)]
struct Registry(OnceLock<u32>);

// 只保存第一次枚举到的合成器名字，不建立完整全局表，也不会启动热插拔事件循环。
impl ObjectData for Registry {
    fn event(self: Arc<Self>, backend: &Backend, msg: Message<ObjectId, OwnedFd>) -> Option<Arc<dyn ObjectData>> {
        let conn = Connection::from_backend(backend.clone());
        let (_, event) = wl_registry::WlRegistry::parse_event(&conn, msg).ok()?;
        if let wl_registry::Event::Global { name, interface, .. } = event
            && interface == "wl_compositor"
        {
            let _ = self.0.set(name);
        }
        None
    }

    // 注册表与连接同寿命，无需在对象移除时回调应用。
    fn destroyed(&self, _: ObjectId) {}
}
delegate_noop!(Registry: ignore WlCompositor);
delegate_noop!(Registry: ignore WlSurface);

fn socket_path(name: OsString) -> Option<PathBuf> {
    let name = PathBuf::from(name);
    if name.is_absolute() {
        return Some(name);
    }
    let root = PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?);
    root.is_absolute().then(|| root.join(name))
}

fn compositor(conn: &Connection, handle: &wayland_client::QueueHandle<Registry>) -> Option<WlCompositor> {
    let globals = Arc::new(Registry::default());
    let registry: wl_registry::WlRegistry = conn.display().send_constructor(wl_display::Request::GetRegistry {}, globals.clone()).ok()?;
    // roundtrip 是屏障：合成器公告一定在其完成前到达；
    // 只用协议第一版已有的 create_surface。
    conn.roundtrip().ok()?;
    let name = *globals.0.get()?;
    Some(registry.bind(name, 1, handle, ()))
}

pub(super) fn probe(api: &DynamicInstance, name: OsString) -> Option<Report> {
    if !wayland_egl::is_available() {
        return None;
    }
    // Electron 没有传递 Wayland FD，不能把陈旧的 WAYLAND_SOCKET 数字当作描述符。
    let socket = UnixStream::connect(socket_path(name)?).ok()?;
    let conn = Connection::from_socket(socket).ok()?;
    let queue = conn.new_event_queue();
    let handle = queue.handle();
    let compositor = compositor(&conn, &handle)?;
    // 不赋予角色、不提交帧；驱动获得实际 wl_surface，但不会打扰正在使用桌面的用户。
    let surface = compositor.create_surface(&handle, ());
    let result = WlEglSurface::new(surface.id(), 1, 1).ok().and_then(|window| Target::Wayland(&conn, &window).probe(api));
    // EGL 和 wl_egl_window 先释放，之后才销毁代理并断开连接。
    surface.destroy();
    result
}
