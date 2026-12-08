//! 真正的 Metadata 助手、临时 HOME 和交付单一起验证逐文件还原，不访问用户安装。
use super::{GAME, Home, JOB, Result, db, game, hash, includes, read_fixture, row, write_fixture};
use anyhow::Context;
use rusqlite::Connection;
use serde_json::json;
use std::{
    fs::{self, File},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

const KIND: &str = "game-config-file";
const DISPLAY: &str = "Options/Display/video.ini";
const AUDIO: &str = "drive_c/Example/audio.conf";
// 保留 BOM、CRLF 和分隔符周围空白，不接受解析后重新编码的恢复。
const VIDEO_BYTES: &[u8] = b"\xef\xbb\xbf[display]\r\nquality = high\r\n";
const AUDIO_BYTES: &[u8] = b"[audio]\nvolume = 40\n";

// 使用玩具资源声明，测试不会给任意第三方游戏造一个默认配置文件名。
fn install_declaration(h: &Home) -> Result {
    let package = h.root().join("resource/Game/Body");
    fs::create_dir_all(package.join("manifests"))?;
    let sources = format!(
        "type='game'\nid='{GAME}'\ngame='Evidence'\nversion='1.0.0'\n\
        [[recovery_files]]\nscope='game'\npath='{DISPLAY}'\n\
        [[recovery_files]]\nscope='prefix'\npath='{AUDIO}'\n\
        [entrypoints]\ncatalog='manifests/index.json'\nicon='icon.png'\n"
    );
    let catalog = serde_json::to_vec(&json!({"schema":2,"type":"game-install","gameId":GAME,"releases":[]}))?;
    // 摘要顺序与生产资源登记相同，打开者必须依据固定交付单而不是现场 TOML。
    let mut files = Vec::new();
    let mut hashes = Vec::new();
    for (name, bytes) in [("sources.toml", sources.as_bytes()), ("icon.png", b"\x89PNG\r\n\x1a\n"), ("manifests/index.json", &catalog)] {
        write_fixture(package.join(name), bytes)?;
        let digest = hash(bytes);
        files.push(json!({"path":name,"size":bytes.len(),"sha256":digest}));
        hashes.push(digest);
    }
    let descriptor = json!({"id":GAME,"schema":1,"type":"game","files":files});
    write_fixture(package.join("manifests/package.json"), serde_json::to_vec(&descriptor)?)?;
    // 与普通资源登记一样绑定配置、图片和清单摘要；测试交付单不能独自授权写入。
    let conn = Connection::open(db(h))?;
    let registered = conn.execute(
        "INSERT INTO game_resources VALUES(?1,'Body','Evidence','1.0.0','manifests/index.json','icon.png','','[]','','',?2)",
        (GAME, hash(hashes.join("\n").as_bytes())),
    );
    registered.context("登记原受管资源修订")?;
    Ok(())
}

struct Settings {
    body: PathBuf,
    video: PathBuf,
    audio: PathBuf,
    display_key: String,
    audio_key: String,
}

fn settings(h: &Home) -> Result<Settings> {
    // 安装在 Metadata 初次建库之后才收到声明，必须走正常的逐项采纳。
    let task = game(h, false)?.root;
    install_declaration(h)?;
    let body = task.join("Body");
    let video = body.join(DISPLAY);
    let audio = task.join("Prefix").join(AUDIO);
    for (path, bytes) in [(&video, VIDEO_BYTES), (&audio, AUDIO_BYTES)] {
        fs::create_dir_all(path.parent().context("测试设置缺少父目录")?)?;
        write_fixture(path, bytes)?;
    }
    // 两套作用域都与同一大任务号绑定；大编号不应经过浮点 JSON 转换。
    let display_key = format!("{GAME}/{JOB}/game/{DISPLAY}");
    let audio_key = format!("{GAME}/{JOB}/prefix/{AUDIO}");
    let report = h.check()?;
    let request = json!({"reportId": report["reportId"], "items":[
        {"id":row(&report, KIND, &display_key)["id"], "action":"accept"},
        {"id":row(&report, KIND, &audio_key)["id"], "action":"accept"}
    ]});
    h.ok(&["ui-metadata", "plan"], Some(&request))?;
    h.ok(&["ui-metadata", "apply"], None)?;
    // 此时才真正建立可信头，后续用例删的是现场而不是归档对象。
    Ok(Settings { body, video, audio, display_key, audio_key })
}

fn queue_restore(home: &Home, key: &str) -> Result {
    // 每次都使用当前报告返回的 ID，不以已知路径绕过宿主的可选性判断。
    let report = home.check()?;
    home.choose_item(&report, row(&report, KIND, key), "restore")
}

fn preserved(parent: &Path) -> Result<Vec<u8>> {
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".ssmt4-recovery-") {
            return read_fixture(entry.path().join("original"));
        }
    }
    Err(anyhow::anyhow!("覆盖前的原件未保留在游戏所在卷").into())
}

#[test]
fn declared_game_files_restore_exact_selected_bytes_to_managed_roots() -> Result {
    let h = Home::new()?;
    let f = settings(&h)?;
    // 存档不属于声明；恢复父目录也不能触及同一任务的独立数据。
    let save = f.body.join("saves/slot.json");
    fs::create_dir_all(f.body.join("saves"))?;
    write_fixture(&save, b"[]")?;
    // 正常磁盘重置可同时丢失文件和父目录，但不得顺带补写另一个候选。
    fs::remove_file(&f.video)?;
    fs::remove_dir(f.video.parent().context("缺少设置父目录")?)?;
    fs::remove_file(&f.audio)?;
    queue_restore(&h, &f.display_key)?;
    h.ok(&["ui-metadata", "apply"], None)?;
    assert_eq!(read_fixture(&f.video)?, VIDEO_BYTES);
    // 另一项虽已有完整副本，但没有出现在本次独立确认中。
    assert!(!f.audio.exists());
    queue_restore(&h, &f.audio_key)?;
    h.ok(&["ui-metadata", "apply"], None)?;
    assert_eq!(read_fixture(&f.audio)?, AUDIO_BYTES);
    assert_eq!(read_fixture(&save)?, b"[]");
    Ok(())
}

#[test]
fn declared_game_files_wait_for_active_game_and_refuse_unsafe_leaf() -> Result {
    let h = Home::new()?;
    let f = settings(&h)?;
    fs::remove_file(&f.video)?;
    queue_restore(&h, &f.display_key)?;
    let lock = File::create(h.root().join("Game").join(format!(".use-{GAME}")))?;
    lock.lock()?;
    // 与游戏工作进程相同的内核锁跨进程有效，即使用户已经确认过恢复。
    h.reject(&["ui-metadata", "apply"])?;
    assert!(!f.video.exists());
    assert_eq!(row(&h.check()?, KIND, &f.display_key)["state"], "runtime-pending");
    drop(lock);
    // 即使目标路径与用户刚选择的一致，也不能借同名链接跨出任务。
    let external = h.0.path().join("unmanaged.ini");
    write_fixture(&external, b"external unchanged")?;
    symlink(&external, &f.video)?;
    h.reject(&["ui-metadata", "apply"])?;
    assert_eq!(read_fixture(&external)?, b"external unchanged");
    assert!(!includes(row(&h.check()?, KIND, &f.display_key), "restore"));
    fs::remove_file(&f.video)?;
    // 离线和拒绝不会吞掉原选择；现场复原后可继续同一待办。
    h.ok(&["ui-metadata", "apply"], None)?;
    assert_eq!(read_fixture(&f.video)?, VIDEO_BYTES);
    Ok(())
}

#[test]
fn declared_game_files_require_fresh_confirmation_and_keep_differing_original() -> Result {
    let h = Home::new()?;
    let f = settings(&h)?;
    write_fixture(&f.video, b"quality=medium\n")?;
    queue_restore(&h, &f.display_key)?;
    // 用户确认的是上一轮现场；修改之后须拒绝旧计划并重新选择。
    let changed = b"quality=low\r\n";
    write_fixture(&f.video, changed)?;
    h.reject(&["ui-metadata", "apply"])?;
    assert_eq!(read_fixture(&f.video)?, changed);
    h.ok(&["ui-metadata", "cancel"], None)?;
    queue_restore(&h, &f.display_key)?;
    h.ok(&["ui-metadata", "apply"], None)?;
    assert_eq!(read_fixture(&f.video)?, VIDEO_BYTES);
    let parent = f.video.parent().context("缺少测试设置目录")?;
    assert_eq!(preserved(parent)?, changed);
    Ok(())
}
