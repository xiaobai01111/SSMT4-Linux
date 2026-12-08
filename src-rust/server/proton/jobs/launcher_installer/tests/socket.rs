//! 从实际 Unix 套接字提交，只以在线收据的渠道读取已登记的交付包，再通过测试 TLS 下载。
//! 资源包的默认渠道与安装渠道不同；装错或离线时不允许先开始传输。

use super::*;
use crate::server::game_install::layout;
use crate::server::{proton::channel, resource_updater};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

#[test]
fn launcher_installer_routes_installed_channel_through_native_socket() -> io::Result<()> {
    let name = concat!(module_path!(), "::launcher_installer_routes_installed_channel_through_native_socket");
    in_test_home(name.trim_start_matches("ssmt4_linux::"), || {
        // 真实宿主与传输共用同一个隔离的进程环境和任务编号空间。
        let fixture = Fixture::new(r#"{"/file":[{"gate_body":[0,"body"]}]}"#)?;
        let dirs = UserDirs::current()?;
        let mut store = Store::for_user()?;
        let data = dirs.data_dir();
        let target = seed_installed(&mut store, &data)?;
        seed_delivery(&data, artifact(fixture.url(1, "/file"), SIZE))?;
        let manager = manager(&store, &fixture)?;
        channel::serve_socket(&manager, false, |socket| check_socket(socket, &manager, (&target, fixture.path("body.release"))))
    })
}

// 写盘失败时带上夹具路径，便于区分来源、游戏入口和安装收据。
fn save_fixture(path: PathBuf, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let saved = fs::write(&path, bytes);
    saved.map_err(|error| io::Error::new(error.kind(), format!("写入夹具 {}：{error}", path.display())))
}

fn seed_installed(store: &mut Store, data: &Path) -> io::Result<PathBuf> {
    let installed = registry::Installed {
        job_id: 91,
        game_id: "test-game".into(),
        folder: "Studio".into(),
        channel: "studio".into(),
        quality: "full".into(),
        version: "1".into(),
        entry: "Game.exe".into(),
        plan_sha256: "a".repeat(64),
    };
    // 盘上入口、Prefix 和收据都必须在同一安装代次中存在；只插一行 SQLite 不算在线。
    let target = data.join("Game/91");
    fs::create_dir_all(target.join(&installed.folder))?;
    fs::create_dir(target.join(layout::PREFIX))?;
    save_fixture(target.join(&installed.folder).join(&installed.entry), b"game data")?;
    save_fixture(target.join(layout::RECEIPT), serde_json::to_vec(&installed)?)?;
    // 与生产登记比对相同字段；这里不需要为夹具再运行完整游戏安装。
    let inserted = store.connection()?.execute(
        "INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            installed.game_id, installed.job_id, installed.folder, installed.channel,
            installed.quality, installed.version, installed.entry, installed.plan_sha256,
        ],
    ).map_err(io::Error::other)?;
    assert_eq!(inserted, 1);
    Ok(target)
}

fn seed_delivery(data: &Path, installer: LauncherInstaller) -> io::Result<()> {
    // 活动来源走常规引导和登记，而非直接填入资源库。
    let bundle = std::env::current_dir()?.join("resource/resource");
    fs::create_dir_all(&bundle)?;
    save_fixture(bundle.join("sources.toml"), "version=1\nsources=[]\n")?;
    let package = data.join("resource/Game/Studio");
    fs::create_dir_all(package.join("manifests/launchers"))?;
    let files = delivery_files(&package, installer)?;
    let delivery = json!({"schema":1,"type":"game","id":"test-game","files":files});
    save_fixture(package.join("manifests/package.json"), serde_json::to_vec(&delivery)?)?;
    assert_eq!(resource_updater::Store::access_user()?.prepare_startup()?, crate::server::StartupResources::Ready);
    Ok(())
}

fn delivery_files(package: &Path, installer: LauncherInstaller) -> io::Result<Vec<Value>> {
    // 默认渠道刻意没有安装包，只有已安装收据的渠道提供受校验的描述文件。
    let config = b"type='game'\nid='test-game'\ngame='Studio'\nversion=1\ndefault_channel='public'\n\
        [entrypoints]\nicon='icon.png'\ncatalog='manifests/index.json'\n[channels.public]\nname='Public'\n\
        [channels.studio]\nname='Studio'\n[channels.studio.prefix_launcher]\n\
        name='Launcher'\npath='Program Files/Studio/Launcher.exe'\ninstaller='manifests/launchers/studio.json'\n";
    let source = json!({"url":installer.url, "size":installer.size, "filename":installer.filename, "sha256":installer.sha256});
    let catalog = json!({"schema":2,"type":"game-install","gameId":"test-game","releases":[]});
    let mut files = Vec::new();
    for (name, body) in [
        ("sources.toml", config.as_slice()),
        ("icon.png", b"\x89PNG\r\n\x1a\n"),
        ("manifests/index.json", &serde_json::to_vec(&catalog)?),
        ("manifests/launchers/studio.json", &serde_json::to_vec(&source)?),
    ] {
        save_fixture(package.join(name), body)?;
        // 逐文件散列原始字节；读取器会以同一交付单分别校验配置与来源。
        let sha256 = Sha256::digest(body).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        files.push(json!({"path":name,"size":body.len(),"sha256":sha256}));
    }
    Ok(files)
}

fn exchange(socket: &Path, input: Value) -> io::Result<Value> {
    let mut client = UnixStream::connect(socket)?;
    // 测试必须在有限时间内读到回执，等待宿主卡死并不是成功拒绝。
    client.set_read_timeout(Some(Duration::from_secs(3)))?;
    writeln!(client, "{input}")?;
    // 每次调用使用新的连接，窗口退出不会对已提交任务发送取消。
    let mut reply = String::new();
    let bytes = BufReader::new(client).read_line(&mut reply)?;
    assert!(bytes > 0);
    Ok(serde_json::from_str(&reply)?)
}

fn enqueue(socket: &Path, game: &str, id: &str) -> io::Result<Value> {
    exchange(socket, json!({"op":"enqueueLauncherInstaller","gameId":game,"jobId":id}))
}

fn check_socket(socket: &Path, manager: &DownloadManager, (target, release): (&Path, PathBuf)) -> io::Result<()> {
    assert_wrong_installation(socket, target)?;
    assert!(manager.list().is_empty());
    // 未办过任何任务：错误安装身份不应产生要另行取消的下载。
    let reply = enqueue(socket, "test-game", "91")?;
    assert_eq!(reply["value"]["releaseId"], RELEASE, "{reply}");
    let id = reply["value"]["jobId"].as_str().unwrap();
    let number = id.parse().map_err(io::Error::other)?;
    // 保证入队应答不会竞争结算；下一次业务调用是清空历史。
    assert_eq!(release_and_wait(manager, number, release)?.phase, Phase::Completed);
    // 先清空再查单项；此时已结束的原生传输尚未写入公共历史。
    assert_eq!(exchange(socket, json!({"op":"clearHistory"}))?, json!({"value": null}));
    let done = exchange(socket, json!({"op":"get","jobId":id}))?;
    assert_eq!(done["value"]["phase"], "complete");
    assert_eq!(done["value"]["historyCleared"], true);
    // 后续点击必须复用已校验文件；Prefix 仍为空说明下载不安装、不执行。
    assert_settled_history(socket, id, &done["value"])?;
    assert_eq!(manager.list().len(), 1);
    assert_eq!(fs::metadata(done["value"]["destinationPath"].as_str().unwrap())?.len(), SIZE);
    // 验证当前位置上的真实文件，并排除向 Wine 容器写入安装副作用。
    assert!(fs::read_dir(target.join(layout::PREFIX))?.next().is_none());
    Ok(())
}

fn assert_settled_history(socket: &Path, id: &str, done: &Value) -> io::Result<()> {
    // 已结算单项沿用公共控制规则，不会再次调用原生传输。
    let cancelled = exchange(socket, json!({"op":"cancel","jobId":id}))?;
    assert_eq!(cancelled["errorCode"], "DOWNLOAD_INVALID_PHASE");

    let page = exchange(socket, json!({"op":"list","scope":"history"}))?;
    assert_eq!(page["value"]["items"], json!([]));
    let saved = enqueue(socket, "test-game", "91")?;
    assert_eq!(saved["value"]["jobId"], id);
    assert_eq!(saved["value"]["historyCleared"], true);
    // 同一回执仍授权复验并重用玩家文件，而不会再次进入可见索引。
    assert_eq!(saved["value"]["destinationPath"], done["destinationPath"]);
    Ok(())
}

fn assert_wrong_installation(socket: &Path, target: &Path) -> io::Result<()> {
    for (game, id) in [("test-game", "92"), ("other-game", "91")] {
        let reply = enqueue(socket, game, id)?;
        let found = reply.get("value");
        assert!(found.is_none(), "{reply}");
    }
    // 数据库登记仍在；仅将磁盘 Prefix 移开，模拟外盘安装离线。
    let prefix = target.join(layout::PREFIX);
    let missing = target.join("OfflinePrefix");
    let moved = fs::rename(&prefix, &missing);
    moved?;
    let outcome = enqueue(socket, "test-game", "91");
    let restored = fs::rename(missing, prefix);
    restored?;
    let offline = outcome?;
    let found = offline.get("value");
    assert!(found.is_none(), "{offline}");
    Ok(())
}
