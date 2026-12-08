//! 来源由可信入口提供，规范目标只能选用该入口登记的命名空间。

use crate::logging::{Event, Source};
use std::{
    collections::BTreeMap,
    io,
    sync::{LazyLock, RwLock},
};

// 分类代表本应用可接受的语义，不承诺原生组件能提供相同的频道。
const BUILT_IN: [(Source, &str); 5] = [
    (
        Source::Nuxt,
        "frontend frontend.lifecycle frontend.router frontend.ui frontend.state
        frontend.api frontend.ipc frontend.render frontend.i18n frontend.performance frontend.exception frontend.nitro",
    ),
    (
        Source::Electron,
        "electron electron.main electron.renderer electron.preload electron.ipc electron.window
        electron.lifecycle electron.chromium electron.gpu electron.network electron.tray electron.updater electron.security electron.crash",
    ),
    (
        Source::Rust,
        "core core.lifecycle core.config core.ipc core.database core.storage core.network core.download
        core.extract core.scheduler core.task core.process core.runtime core.prefix core.launcher core.registry
        core.dependency core.graphics core.hardware core.plugin core.security core.performance core.diagnostics core.panic",
    ),
    (
        Source::External,
        "runtime runtime.proton runtime.proton.launch runtime.proton.compat runtime.wine
        runtime.wine.server runtime.wine.dll runtime.wine.seh runtime.wine.thread runtime.wine.process
        runtime.wine.registry runtime.wine.sync runtime.wine.memory runtime.wine.audio runtime.wine.input
        runtime.wine.network runtime.wine.mono runtime.wine.gecko runtime.container runtime.gstreamer
        graphics graphics.dxvk graphics.dxvk.d3d8 graphics.dxvk.d3d9 graphics.dxvk.d3d10 graphics.dxvk.d3d11
        graphics.dxvk.dxgi graphics.dxvk.nvapi graphics.vkd3d graphics.vkd3d.shader graphics.wined3d
        graphics.vulkan graphics.vulkan.loader graphics.vulkan.validation graphics.vulkan.driver graphics.opengl
        graphics.shader.cache graphics.gpu.device graphics.gpu.memory graphics.gpu.hang graphics.gamescope graphics.mangohud
        application application.launch application.stdout application.stderr application.debugstr application.lifecycle
        application.process application.exit application.crash application.resource application.native",
    ),
    (
        Source::System,
        "system system.kernel system.journal system.oom system.coredump system.filesystem system.permission
        system.display.x11 system.display.wayland system.audio.pipewire system.audio.pulseaudio system.driver.nvidia
        system.driver.amd system.driver.intel system.sandbox",
    ),
];

// 扩展项由固定来源树约束，不能注册一个冒充其他入口的来源。
pub struct SourceRegistry {
    // 固定项不加锁；只有扩展名和列表读取访问动态表。
    known: BTreeMap<&'static str, Source>,
    custom: RwLock<BTreeMap<String, Source>>,
}

// 启动时索引内置名称，避免每条消息反复拆分类别列表。
static REGISTRY: LazyLock<SourceRegistry> = LazyLock::new(|| SourceRegistry {
    known: BUILT_IN.iter().flat_map(|&(source, names)| names.split_ascii_whitespace().map(move |name| (name, source))).collect(),
    custom: RwLock::default(),
});

pub fn registry() -> &'static SourceRegistry {
    &REGISTRY
}

impl SourceRegistry {
    // 注册只扩展固定来源树，不能重写宿主既有的源类别。
    /// 只能由可信的生产者注册；渲染器仅允许使用已经登记的前端来源。
    pub fn register(&self, name: &str, source: Source) -> io::Result<()> {
        if !namespace(name) || !source.owns(name) || super::public_text::has_credentials(name) {
            return Err(invalid("诊断来源无效"));
        }
        if self.known.get(name) == Some(&source) {
            return Ok(());
        }
        // 限制扩展数量，错误或异常生产者不能无限扩大来源树。
        let mut custom = self.custom.write().unwrap_or_else(|error| error.into_inner());
        if custom.len() >= 256 && !custom.contains_key(name) {
            return Err(invalid("诊断来源注册表已满"));
        }
        custom.insert(name.into(), source);
        Ok(())
    }

    /// 用于界面构造来源树；有序结果不随注册顺序改变。
    pub fn targets(&self) -> Vec<String> {
        let custom = self.custom.read().unwrap_or_else(|error| error.into_inner());
        let mut targets: Vec<_> = self.known.keys().map(|&name| name.to_owned()).chain(custom.keys().cloned()).collect();
        targets.sort_unstable();
        targets
    }

    // 历史标签可能来自旧写者；不重放当前注册表未能证明归属的扩展名。
    pub(super) fn history_source(&self, name: &str) -> Option<Source> {
        let source = self.known.get(name)?;
        Some(*source)
    }

    // 较常见的内置分类不获取动态表读锁。
    fn accepts(&self, source: Source, name: &str) -> bool {
        if let Some(owner) = self.known.get(name) {
            return source == *owner;
        }
        let custom = self.custom.read().unwrap_or_else(|error| error.into_inner());
        let owner = custom.get(name);
        owner == Some(&source)
    }

    /// 原生提供的目标优先，缺失时才从历史模块和事件分类。
    pub fn resolve(&self, source: Source, event: &Event) -> String {
        if let Some(target) = event.target.as_deref().and_then(|name| self.resolve_name(source, name)) {
            return target;
        }
        // 旧事件的通用 core 模块仍由映射表分类，不能遮住生命周期等具体目标。
        if event.module != "core" && self.accepts(source, &event.module) {
            return event.module.clone();
        }
        legacy_target(source, &event.module, &event.event).into()
    }

    /// 第三方子频道不在注册表时保留已知祖先，不把未知后缀当成分类事实。
    // Rust 门面使用双冒号；其他入口只接受原样点分目标。
    pub fn resolve_name(&self, source: Source, name: &str) -> Option<String> {
        // 原始拼写在转换前限长，避免为不可接受的外部目标分配新字符串。
        if name.len() > 120 {
            return None;
        }
        if source == Source::Rust && name.contains("::") {
            let mut canonical = name.replace("::", ".");
            canonical.truncate(self.known_ancestor(source, &canonical)?);
            return Some(canonical);
        }
        Some(name[..self.known_ancestor(source, name)?].to_owned())
    }

    fn known_ancestor(&self, source: Source, name: &str) -> Option<usize> {
        if !namespace(name) || !source.owns(name) {
            return None;
        }
        // 最具体的祖先优先。使用借用切片，不为每个候选前缀分配字符串。
        std::iter::successors(Some(name), |prefix| prefix.rsplit_once('.').map(|parts| parts.0))
            .find(|prefix| self.accepts(source, prefix))
            .map(str::len)
    }
}

impl Source {
    // 一级根固定来源所有权；同名模块可以在不同来源树分别定义。
    fn owns(self, target: &str) -> bool {
        let root = target.split('.').next();
        [
            ("frontend", Self::Nuxt),
            ("electron", Self::Electron),
            ("core", Self::Rust),
            ("runtime", Self::External),
            ("graphics", Self::External),
            ("application", Self::External),
            ("system", Self::System),
        ]
        .iter()
        .any(|&(name, owner)| root == Some(name) && owner == self)
    }
}

// 渲染器的通用 Nuxt 模块还依赖事件名区分生命周期、渲染和异常。
const NUXT_EVENTS: &[(&str, &str)] = &[
    ("vue_error", "frontend.render"),
    ("resource_load_failed", "frontend.render"),
    ("window_error", "frontend.exception"),
    ("unhandled_rejection", "frontend.exception"),
    ("app_error", "frontend.exception"),
    ("log_delivery_failed", "frontend.ipc"),
];

// 只映射已知的旧模块；绝不把不可信字符串拼接成规范来源。
const LEGACY: &[(Source, &str, &str)] = &[
    (Source::Nuxt, "ui", "frontend.ui"),
    (Source::Nuxt, "download", "frontend.api"),
    (Source::Electron, "download_center", "electron.ipc"),
    (Source::Electron, "system_info", "electron.ipc"),
    (Source::Electron, "game_profile", "electron.ipc"),
    (Source::Electron, "chromium", "electron.chromium"),
    (Source::Electron, "preload", "electron.preload"),
    (Source::Rust, "core", "core.lifecycle"),
    (Source::Rust, "startup", "core.lifecycle"),
    (Source::Rust, "server", "core.lifecycle"),
    (Source::Rust, "download", "core.download"),
    (Source::Rust, "proton", "core.runtime"),
    (Source::Rust, "game_install", "core.task"),
    (Source::Rust, "launcher", "core.launcher"),
    (Source::Rust, "game_launch", "core.launcher"),
    (Source::Rust, "cache_management", "core.storage"),
    (Source::Rust, "filesystem", "core.storage"),
    (Source::Rust, "logging", "core.diagnostics"),
    (Source::Rust, "config", "core.config"),
    (Source::Rust, "database", "core.database"),
    (Source::Rust, "panic", "core.panic"),
    (Source::External, "proton", "runtime.proton"),
    (Source::External, "wine", "runtime.wine"),
    (Source::External, "dxvk", "graphics.dxvk"),
    (Source::External, "vkd3d", "graphics.vkd3d"),
    (Source::External, "wined3d", "graphics.wined3d"),
    (Source::External, "gstreamer", "runtime.gstreamer"),
    (Source::External, "vulkan", "graphics.vulkan"),
];

// 只将已知模块和事件映射到来源，未知项保留通用分类。
fn legacy_target(source: Source, module: &str, event: &str) -> &'static str {
    if (source, module) == (Source::Nuxt, "nuxt") {
        return NUXT_EVENTS.iter().find_map(|&(name, target)| (name == event).then_some(target)).unwrap_or("frontend");
    }
    LEGACY
        .iter()
        .find_map(|&(owner, name, target)| ((owner, name) == (source, module)).then_some(target))
        .unwrap_or_else(|| fallback(source))
}

fn fallback(source: Source) -> &'static str {
    match source {
        Source::Nuxt => "frontend",
        Source::Electron => "electron.main",
        Source::Rust => "core",
        Source::External => "application.native",
        Source::System => "system",
    }
}

fn namespace(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 96
        && value
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
