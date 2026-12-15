//! 隔离发行目录内的测试授权只指向本地 HTTPS 夹具。实际调度、验证和结算都走生产实现。

use super::*;
use crate::server::download::http_fixture::Fixture;
use std::{
    env,
    process::Command,
    thread,
    time::{Duration, Instant},
};

const VERSION: &str = "126.1211.0";
const CHILD: &str = "SSMT4_TEST_OVERTONE_QUEUE";
const NAME: &str = concat!(module_path!(), "::overtone_downloads_all_members_before_settling");

// 临时发行目录随子进程定位，不能更改源码树或宿主进程的可信发行表。
#[test]
fn overtone_downloads_all_members_before_settling() -> io::Result<()> {
    if let Some(root) = env::var_os(CHILD) {
        return run_queue(Path::new(&root));
    }
    // 只注册批准的三个资源路径，其他请求一律收到 404。
    let mut routes = serde_json::Map::new();
    for member in ["dxgi", "d3d12", "start"] {
        let path = format!("/releases/download/runtime-v{VERSION}/overtone-{member}.dll");
        routes.insert(path, serde_json::json!([{"repeat":true}]));
    }
    let fixture = Fixture::new(&serde_json::to_string(&routes)?)?;
    configure(&fixture)?;
    let home = fixture.path("home");
    fs::create_dir(&home)?;
    // 直接复用测试进程的可执行文件，避免并行测试复制正在执行的二进制文件。
    let result = Command::new(env::current_exe()?)
        .env(CHILD, fixture.path(""))
        .args(["--exact", NAME.trim_start_matches("ssmt4_linux::"), "--nocapture"])
        .env("HOME", &home)
        .env_remove(crate::RESOURCE_ENV)
        .env_remove("SSMT4_DESKTOP_PORT")
        .current_dir(&home)
        .output()?;
    // 过滤名变化时，零项执行也会返回成功，必须核对实际通过数量。
    let output = String::from_utf8_lossy(&result.stdout);
    assert!(result.status.success() && output.contains("1 passed"), "{output}\n{}", String::from_utf8_lossy(&result.stderr));
    Ok(())
}

fn configure(fixture: &Fixture) -> io::Result<()> {
    let url = fixture.url(1, &format!("/releases/tag/runtime-v{VERSION}"));
    let written = fs::write(fixture.path("url"), url);
    written.map_err(|err| io::Error::new(err.kind(), format!("保存临时发行地址失败：{err}")))
}

// 独立子进程用测试密钥签名。只替换三件套的下载地址、大小与摘要，走实际资源解析入口。
fn local_catalog(root: &Path) -> io::Result<Vec<u8>> {
    let mut table: toml::Table = crate::server::migoto::catalog_fixture()?;
    let releases = table["overtone_releases"].as_array_mut().expect("签名夹具包含发行表");
    // 新增测试标签，只靠资源清单选中它。兼容区仍保留原来的正式标签。
    let mut row = releases.first().expect("保留历史版本").clone();
    row["version"] = VERSION.into();
    row["release_url"] = fs::read_to_string(root.join("url"))?.into();
    // 夹具每个地址均返回相同的 65537 字节，只有实际请求三件才能达到总量。
    for member in ["dxgi", "d3d12", "start"] {
        row[member]["size"] = 65537.into();
        row[member]["sha256"] = "186ecbca9e96dd4161bddd2a1b83578f69841c33036c83244c72e9d7ee1fd058".into();
    }
    releases.push(row);
    table["release_selection"]["overtone"] = VERSION.into();
    crate::server::migoto::sign_fixture(&table)
}

fn run_queue(root: &Path) -> io::Result<()> {
    let _session = crate::server::filesystem::locations::writer_session()?;
    drop(crate::server::database::for_user()?);
    let data = UserDirs::current()?.data_dir();
    let source = data.join("resource/3DMigoto");
    fs::create_dir_all(&source)?;
    fs::write(source.join("sources.toml"), local_catalog(root)?)?;
    // 证书只传给临时 HOME 的下载器，不修改全局证书设置。
    let cache = Store::for_user()?.root.clone();
    let ca = fs::read(root.join("ca.pem"))?;
    let manager = DownloadManager::with_test_ca_at(&cache, &ca).map_err(io::Error::other)?;
    let center = Center::attach(&manager)?;
    // 在工人领单前重复提交同一版本，验证排队阶段的任务去重。
    let job = center.enqueue_migoto("overtone", VERSION)?;
    assert_eq!(center.enqueue_migoto("overtone", VERSION)?.job_id, job.job_id);
    // 检查失败也先停止工人，再销毁临时数据和 HTTPS 服务。
    thread::scope(|scope| {
        let worker = scope.spawn(|| center.run_migoto());
        let result = verify_job(&center, job.job_id);
        center.stop_accepting();
        worker.join().expect("资源包任务线程正常退出")?;
        result
    })?;
    manager.shutdown().map_err(io::Error::other)
}

// 观察真正的历史结算，不能用暂存文件或预先写入的成功记录代替。
fn verify_job(center: &Center<'_>, id: i64) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let row = center.lookup(id)?;
        if row.phase == "complete" {
            // 总量只能是三个实际发布文件之和，单个主附件或两件之和都不成立。
            let files = UserDirs::current()?.data_dir().join("3DMigoto/packages/overtone").join(VERSION).join("files");
            let mut size = 0;
            for name in ["dxgi", "d3d12", "start"] {
                size += fs::metadata(files.join(format!("overtone-{name}.dll")))?.len();
            }
            assert_eq!((row.total, row.received), (Some(size), size));
            break;
        }
        if matches!(row.phase.as_str(), "paused" | "failed") || Instant::now() > deadline {
            return Err(io::Error::other(format!("Overtone 下载异常 {} {:?}", row.phase, row.error)));
        }
        thread::sleep(Duration::from_millis(30));
    }
    // 已完成后再入队必须逐个校验文件并复用同一条历史。
    let reused = center.enqueue_migoto("overtone", VERSION)?;
    assert_eq!((reused.job_id, reused.phase.as_str()), (id, "complete"));
    Ok(())
}
