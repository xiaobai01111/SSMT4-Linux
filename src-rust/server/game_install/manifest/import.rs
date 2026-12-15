//! 自动入口只来自同渠道发布目标，不读取用户目录来猜测程序名。

use super::{catalog, invalid, references, validate_path};
use crate::server::resource_updater::game::InstallSource;
use std::{borrow::Cow, io, path::Path};

pub(crate) fn validate_import_entry(path: &str) -> io::Result<()> {
    validate_path(path)?;
    if !Path::new(path).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
        return Err(invalid("游戏入口必须是根目录内的相对 .exe 路径"));
    }
    Ok(())
}

// 独立导入的路径同时受宿主 IPC 和 Linux 目录分量约束；Windows 专有规则在确定运行模式后再查。
pub(crate) fn validate_import_path(path: &str) -> io::Result<()> {
    let bad = |part: &str| matches!(part, "" | "." | "..") || part.len() > 255;
    if path.split('/').any(bad) || path.contains(['\\', ':']) || path.chars().any(char::is_control) {
        return Err(invalid("游戏入口必须是根目录内的相对路径"));
    }
    Ok(())
}

pub(crate) fn import_entry<'a>(source: &InstallSource, game: &str, (channel, manual): (&str, &'a str)) -> io::Result<Cow<'a, str>> {
    let targets = references(source, game)?;
    require_channel(source, &targets, channel)?;
    let entries = targets.iter().filter(|r| r.selection.channel == channel).map(|r| published_entry(source, game, r));
    if manual.is_empty() {
        return automatic_entry(entries).map(Cow::Owned);
    }
    // 手动路径仍要通过渠道的启动器策略，不能把一个启动器发行包变成直启游戏。
    validate_import_path(manual)?;
    for entry in entries {
        entry?;
    }
    Ok(Cow::Borrowed(manual))
}

fn require_channel(source: &InstallSource, targets: &[catalog::Reference], channel: &str) -> io::Result<()> {
    // 空字符串只代表明确的无渠道；不会读取来源设置的默认渠道。
    let mut keys = source.import_channels().chain(targets.iter().map(|reference| reference.selection.channel.as_str())).peekable();
    let declared = if keys.peek().is_none() { channel.is_empty() } else { keys.any(|key| key == channel) };
    if !declared {
        return Err(invalid("资源未声明所选游戏渠道，请明确选择渠道"));
    }
    Ok(())
}

fn published_entry(source: &InstallSource, game: &str, reference: &catalog::Reference) -> io::Result<String> {
    let bytes = source.target(&reference.path, &reference.sha256)?;
    let target = catalog::target(&bytes, game, &reference.selection)?;
    // 有 C: 入口的向导目标发布的是官方启动器，不是可直启的游戏正文。
    if target.install.prefix_entry().is_some() {
        return Err(io::Error::other(crate::UiIssue::new(
            "GAME_IMPORT_LAUNCHER_REQUIRED",
            "请先安装此渠道的官方启动器，再关联外部游戏目录",
        )));
    }
    Ok(target.entry)
}

fn automatic_entry(entries: impl IntoIterator<Item = io::Result<String>>) -> io::Result<String> {
    let mut published = None;
    let mut ambiguous = false;
    // 即使入口不一致，也要继续确认同渠道没有只能关联的官方启动器。
    for entry in entries {
        let entry = entry?;
        validate_import_path(&entry)?;
        if let Some(first) = &published {
            ambiguous |= first != &entry;
        } else {
            published = Some(entry);
        }
    }
    // 多个画质只在入口一致时可以共用自动值；否则请玩家从根内明确选择。
    published.filter(|_| !ambiguous).ok_or_else(|| {
        io::Error::other(crate::UiIssue::new("GAME_IMPORT_ENTRY_REQUIRED", "所选渠道未发布唯一的游戏入口，请填写根目录内的游戏入口"))
    })
}
