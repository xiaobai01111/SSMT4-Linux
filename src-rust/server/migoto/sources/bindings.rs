//! 从读入的游戏清单验证最终能力，不依赖安装记录，也不维护第二份游戏名单。

use super::{Importer, importers};
use crate::server::{
    migoto::{MigotoMode, Protocol},
    resource_updater::game::loader_bindings,
};
use std::{collections::BTreeSet, fs, io, path::Path};

// 测试资料故意使用不同的目录、导入器和游戏名称，唯一关联键为 game_id。
const SOURCE: &str = "[[sources]]\nid='sample'\nname='Sample'\nrepo='example/sample'\ngame_id='game-a'\n";
const GAME: &str = "type='game'\nid='game-a'\n";

fn modes(entry: &Importer) -> BTreeSet<&'static str> {
    entry.capabilities().iter().map(|cap| cap.mode.folder()).collect()
}

#[test]
fn game_may_restrict_but_never_expand_the_importer() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let root = data.path().join("resource");
    let source = root.join("3DMigoto/sources.toml");
    fs::create_dir_all(root.join("3DMigoto"))?;
    fs::write(&source, SOURCE)?;
    let current_modes = || importers(data.path()).map(|items| modes(&items[0]));
    let id = MigotoMode::for_protocol(Protocol::Importer)?.folder();
    let allowed = BTreeSet::from([id]);
    // 缺失游戏资料、手动添加的旧版清单和未安装的游戏都可以使用已登记范围。
    assert_eq!(current_modes()?, allowed);
    assert!(!root.join("Game").exists());
    fs::create_dir_all(root.join("Game/Demo"))?;
    let game = root.join("Game/Demo/sources.toml");
    fs::write(&game, GAME)?;
    assert_eq!(current_modes()?, allowed);
    // 显式空数组与完全省略 runtime 的旧包含义不同。
    let declare = |ids: &str| fs::write(&game, format!("{GAME}[runtime]\nenvironment='environment'\nloaders=[{ids}]"));
    declare("")?;
    assert!(current_modes()?.is_empty());
    // 运行声明改动下一次读取即生效。缺失依赖或来源明确禁止时，即便游戏列出 ID 也不授权。
    let second = MigotoMode::for_protocol(Protocol::Proxy)?.folder();
    declare(&format!("'{id}', '{second}'"))?;
    assert_eq!(current_modes()?, allowed);
    fs::write(source, format!("{SOURCE}loaders=['{second}']"))?;
    assert!(current_modes()?.is_empty());
    Ok(())
}

#[test]
fn invalid_declarations_do_not_fall_back_to_unrestricted_importers() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let root = data.path().join("resource/Game");
    fs::create_dir_all(root.join("Demo"))?;
    let game = root.join("Demo/sources.toml");
    let id = MigotoMode::for_protocol(Protocol::Importer)?.folder();
    let duplicate = format!("['{id}','{id}']");
    // 其他模块虽然存在，也不能用作运行环境。未知字段不能被静默忽略。
    for table in [
        "['environment', []]",
        "{environment='loaders',loaders=[]}",
        "{environment='environment',loaders=['not.registered']}",
        &format!("{{environment='environment',loaders={duplicate}}}"),
        "{environment='environment',loaders=[],extra=true}",
        "{environment='environment'}",
        "{loaders=[]}",
    ] {
        fs::write(&game, format!("{GAME}runtime={table}"))?;
        let error = loader_bindings(data.path()).unwrap_err();
        assert!(error.to_string().contains("Game/Demo/sources.toml"), "{table}");
    }
    // 同一游戏不可由多个目录决定加载器，目录顺序不能改变最终授权。
    fs::write(&game, format!("{GAME}[runtime]\nenvironment='environment'\nloaders=[]"))?;
    fs::create_dir(root.join("Other"))?;
    fs::copy(game, root.join("Other/sources.toml"))?;
    assert!(loader_bindings(data.path()).is_err());
    Ok(())
}

#[test]
fn published_game_bindings_resolve_to_available_capabilities() -> io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let entries = importers(root)?;
    let bindings = loader_bindings(root)?;
    assert!(!bindings.is_empty());
    // 使用真实签名目录核对资源声明；未登记导入器的游戏可以明确声明空数组。
    for (game, declared) in bindings {
        let actual = entries.iter().find(|entry| entry.game_id == game).map(modes).unwrap_or_default();
        assert_eq!(actual, declared.into_iter().map(MigotoMode::folder).collect(), "{game}");
    }
    Ok(())
}
