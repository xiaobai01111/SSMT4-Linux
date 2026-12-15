//! 旧版读取普通 sources，新版用验签后的发行选择覆盖组件字段。游戏配置与活动版本解耦。

use super::{
    Archive, PinnedRelease, Source, Sources, archives::valid_patterns, artifacts, compiler, invalid, origins, overtone,
    valid_pinned_release, valid_repo,
};
use crate::server::migoto::endpoint::endpoint;
use std::{collections::HashSet, io};

fn ambiguous() -> io::Error {
    invalid("3DMigoto 签名清单缺少发行记录，或同一版本存在多份记录。")
}

impl Sources {
    // 第一组仍是旧任务和旧客户端的仓库协议。只追加整组模板，避免跨版本组合地址。
    pub(super) fn routes(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self).chain(&self.release_routes)
    }

    // 一个新路由必须覆盖所有受保护的 ZIP，不能从前一代拼出部分配置。
    fn check_routes(&self) -> io::Result<()> {
        let required: HashSet<_> = self.sources.iter().filter(|s| Archive::for_id(&s.id).protected()).map(|s| &s.id).collect();
        for route in &self.release_routes {
            route.github_releases.as_ref().ok_or_else(ambiguous)?.validate()?;
            if !route.covers(&required) {
                return Err(invalid("3DMigoto 历史仓库或附件模板无效、重复或不完整。"));
            }
        }
        Ok(())
    }

    // 先看总数再比较集合，缺项、重复和额外的普通仓库都不能通过。
    fn covers(&self, required: &HashSet<&String>) -> bool {
        let provided: HashSet<_> = self.sources.iter().filter(|source| valid_route(source)).map(|source| &source.id).collect();
        self.sources.len() == required.len() && &provided == required
    }

    // 任何一个未激活的历史版本也可能被离线回执引用，必须和活动版本一起验证。
    pub(super) fn check_history(&self) -> io::Result<()> {
        let selected = self.release_selection.as_ref().ok_or_else(ambiguous)?;
        // 每个版本唯一确定三个有序附件。不能用相同标签重发另一组 DLL。
        let mut versions = HashSet::new();
        for row in &self.overtone_releases {
            if !versions.insert(&row.version) || !row.valid()? {
                return Err(overtone::unknown());
            }
        }
        check_direct(&self.overtone_compilers, artifacts::compiler()?, ".zip")?;
        check_direct(&self.reshade_releases, artifacts::installer()?, ".exe")?;
        overtone::find(self, &selected.overtone)?;
        compiler::find(self, &selected.compiler)?;
        self.reshade_pin(&selected.reshade)?;
        self.check_routes()
    }

    pub(super) fn reshade_pin(&self, version: &str) -> io::Result<&PinnedRelease> {
        // 历史回执只按版本查找。相同标签有多条记录时拒绝整组。
        let mut rows = self.reshade_releases.iter().filter(|pin| pin.version == version);
        let pin = rows.next().ok_or_else(origins::reshade_origin)?;
        rows.next().is_none().then_some(pin).ok_or_else(origins::reshade_origin)
    }

    pub(super) fn select(&mut self, policy: &Self) -> io::Result<()> {
        let selected = policy.release_selection.as_ref().ok_or_else(ambiguous)?;
        let runtime = overtone::find(policy, &selected.overtone)?;
        let compiler = compiler::find(policy, &selected.compiler)?;
        let reshade = policy.reshade_pin(&selected.reshade)?;
        let installer = artifacts::installer()?;
        // 只覆盖显式登记过的组件，不为其他游戏开启 Overtone 或 ReShade。
        for source in &mut self.sources {
            if let Some(mapping) = &mut source.overtone {
                mapping.select(runtime);
                source.overtone_compiler = Some(compiler::select(compiler)?);
            }
            if source.id == installer {
                source.pinned = Some(reshade.clone());
            }
        }
        self.select_routes()
    }

    // 新请求使用最后追加的完整路由，旧任务继续匹配签名历史。
    fn select_routes(&mut self) -> io::Result<()> {
        let Some(route) = self.release_routes.pop() else { return Ok(()) };
        self.github_releases = route.github_releases;
        // 仓库协议变化不覆盖已登记的 ZIP、游戏绑定和启动参数。
        for entry in route.sources {
            let source = self.sources.iter_mut().find(|source| source.id == entry.id).ok_or_else(ambiguous)?;
            source.repo = entry.repo;
            source.assets = entry.assets;
        }
        Ok(())
    }
}

// 每个受保护的压缩包只有一种 x86_64 附件格式。
fn valid_route(entry: &Source) -> bool {
    let Some(patterns) = entry.assets.as_ref().and_then(|assets| assets.x86_64.as_ref()) else { return false };
    Archive::for_id(&entry.id).protected() && valid_repo(&entry.repo) && patterns.len() == 1 && valid_patterns(&entry.id, patterns)
}

// 压缩包和解包后的 DLL 摘要由不同字段校验，安装器和编译器不能混用附件类型。
fn check_direct(pins: &[PinnedRelease], id: &str, extension: &str) -> io::Result<()> {
    let mut versions = HashSet::new();
    for pin in pins {
        let direct = pin.direct.as_ref().ok_or_else(ambiguous)?;
        let valid = valid_pinned_release(id, (&pin.version, pin.size, &pin.published_at));
        if !versions.insert(&pin.version) || !valid || !direct.url.ends_with(extension) {
            return Err(ambiguous());
        }
        endpoint(&direct.url, &[])?;
    }
    Ok(())
}
