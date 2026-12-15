//! 桌面更新按行读取进度，普通 CLI 的标准输出仍只有最终回执。

use crate::server::resource_version::ResourceVersion;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
};

// 每个资源助手只受理一次发布；该值只对带桌面确认的发布存在。
static DESKTOP_GAMES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

pub(super) fn desktop_games(count: usize) -> io::Result<()> {
    DESKTOP_GAMES.set(count).map_err(|_| io::Error::other("资源发布请求重复"))
}

static ENABLED: LazyLock<AtomicBool> = LazyLock::new(|| AtomicBool::new(std::env::var_os("SSMT4_RESOURCE_PROGRESS").is_some()));

fn emit(event: impl FnOnce() -> Value) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let mut out = io::stdout().lock();
    if writeln!(out, "{}", event()).and_then(|()| out.flush()).is_err() {
        // 进度管道断开后停止推送，已开始的发布仍按自身的事务边界结束。
        ENABLED.store(false, Ordering::Relaxed);
    }
}

pub(super) fn manifests(count: usize) {
    // 包含总索引；游戏包数量由同一固定提交的检测回执给出。
    let registered = DESKTOP_GAMES.get();
    emit(|| match registered {
        Some(games) => json!({"total":count+games}),
        None => json!({"manifests":count}),
    });
}

pub(super) fn current(name: &str) {
    emit(|| json!({ "current": name }));
}

pub(super) fn finished(name: &str, version: Option<ResourceVersion>) {
    // 版本文本避免精度损失；游戏的配置版本另从登记表读取。
    emit(|| json!({ "finished": name, "version": version.map(|v| v.to_string()) }));
}
