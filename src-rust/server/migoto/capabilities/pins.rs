//! 下载入口只展示与本次游戏映射完全匹配的受保护发行。
use super::{Archive, Dependency, DependencyKind, Importer, MigotoMode};
use crate::server::migoto::{Protocol, artifacts, sources};

// 有发行版本的依赖通过对应的凭据解析，缺少凭据时不向页面展示可执行的选择。
pub(super) fn resolve(importer: &Importer, mode: MigotoMode, (role, kind): (&'static str, DependencyKind)) -> Option<Dependency> {
    let source = &mode.definition().source;
    match kind {
        DependencyKind::ProxyPackage => proxy(importer, role, mode),
        DependencyKind::Configuration => configuration(importer, role, source),
        DependencyKind::AddonPackage | DependencyKind::AddonHost => {
            let package = (kind == DependencyKind::AddonPackage).then_some(source.as_str());
            addon(importer, role, package)
        }
        DependencyKind::NativeLibraries => native(importer, role, source),
        DependencyKind::Compiler => compiler(importer, role),
        _ => None,
    }
}

fn configuration(importer: &Importer, role: &'static str, source: &'static str) -> Option<Dependency> {
    // 共享代理的适配包仍由各加载器独立钉选。
    let adapter = importer.dx12.as_ref()?.adapter.as_ref().filter(|pin| pin.package() == source)?;
    let mut dependency = Dependency::source(role, source);
    dependency.version = Some(adapter.version.clone());
    Some(dependency)
}

fn addon(importer: &Importer, role: &'static str, package: Option<&'static str>) -> Option<Dependency> {
    let mapping = importer.wwmi_dx12.as_ref()?;
    if let Some(source) = package {
        return (mapping.package == source).then(|| {
            let archive = Archive::new(source, mapping.size, &mapping.sha256);
            Dependency::release(role, Some(&mapping.version), Some(archive))
        });
    }
    // 手动宿主仍是一项依赖，旧清单可没有受管版的发行身份。
    let pin = mapping.reshade.as_ref();
    let archive = pin.map(|item| Archive::new(item.package(), item.size, &item.sha256));
    Some(Dependency::release(role, pin.map(|item| item.version.as_str()), archive))
}

fn native(importer: &Importer, role: &'static str, source: &'static str) -> Option<Dependency> {
    let pin = importer.overtone.as_ref()?.pin().ok()?;
    let archive = Archive::new(source, pin.size, &pin.sha256);
    Some(Dependency::release(role, Some(&pin.version), Some(archive)))
}

fn compiler(importer: &Importer, role: &'static str) -> Option<Dependency> {
    // 编译器属于另一份受信任发行，不能扫描已选运行库补齐。
    let config = importer.overtone.as_ref()?.compiler.as_ref()?;
    let pin = sources::compiler::release(&config.version).ok()?;
    let archive = Archive::new(artifacts::compiler().ok()?, pin.size, &pin.sha256);
    Some(Dependency::release(role, Some(&pin.version), Some(archive)))
}

fn proxy(importer: &Importer, role: &'static str, mode: MigotoMode) -> Option<Dependency> {
    // 两种挂载策略可共享同一份代理签名，额外配置使用自己的来源。
    let pin = importer.dx12.as_ref()?;
    let proxy = pin.proxy().ok()?;
    if mode.protocol() == Protocol::Proxy && mode.definition().source != proxy {
        return None;
    }
    let provider =
        MigotoMode::all().map(MigotoMode::definition).find(|loader| loader.protocol == Protocol::Proxy && loader.source == proxy)?;
    let archive = pin.package.as_ref().zip(importer.bunny_pin).map(|(_, (size, digest))| Archive::new(&provider.source, size, &digest));
    Some(Dependency::release(role, Some(&pin.version), archive))
}
