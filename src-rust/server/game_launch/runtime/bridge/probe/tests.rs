//! 不需要 FUSE 或玩家数据，挂载成功必须同时有进程与文件系统两份证据。
use super::*;

#[test]
fn exit_codes_keep_cleanup_separate_from_success() -> io::Result<()> {
    // 只有 21 同时表示业务失败和仍需执行后置脚本。
    for (code, failed, cleanup) in [(20, false, true), (21, true, true), (22, true, false)] {
        assert_eq!(outcome(Some(code))?, json!({"failed":failed,"cleanup":cleanup}));
    }
    for (code, message) in [(23, "入口"), (24, "配置或运行库"), (25, "ReShade"), (26, "绑定挂载")] {
        assert!(outcome(Some(code)).unwrap_err().to_string().contains(message));
    }
    // bwrap 或脚本意外退出 0 也不是游戏进程的成功凭据。
    for status in [None, Some(0), Some(1), Some(27)] {
        assert_eq!(outcome(status).unwrap_err().to_string(), MOUNT_FAILED);
    }
    Ok(())
}

#[test]
fn mount_requires_exact_writeback_and_a_successful_probe() -> io::Result<()> {
    let owner = tempfile::tempdir_in("/tmp")?;
    let root = owner.path();
    prepare(root, MigotoMode::for_protocol(Protocol::Proxy)?)?;
    let marker = root.join("probe/written");
    // 写入只在命名空间内可见，或意外写入其他内容时，不能通过依赖检查。
    assert!(verify(root, Some(20)).is_err());
    fs::write(&marker, "wrong")?;
    assert!(verify(root, Some(20)).is_err());
    fs::write(marker, "write")?;
    assert!(verify(root, Some(21)).is_err());
    verify(root, Some(20))
}

#[test]
fn mount_protocol_uses_only_the_synthetic_game_and_the_bundled_script() -> io::Result<()> {
    // 只构造命令，不运行占位工具。使用含空格的目录核实路径始终是单个参数。
    let tools = json!({"bwrap":"wrap","bash":"shell","mergerfs":"merge","unshare":"user","setpriv":"priv","mount":"bind","stat":"stat"});
    for (overtone, kind) in [(false, "proxy"), (true, "native-compiler")] {
        let owner = tempfile::Builder::new().prefix("probe test ").tempdir_in("/tmp")?;
        let root = owner.path();
        let mode = MigotoMode::for_protocol(if overtone { Protocol::Native } else { Protocol::Proxy })?;
        prepare(root, mode)?;
        let args = arguments(root, &tools, mode)?;
        let index = args.iter().position(|arg| arg == "--").expect("挂载命令分隔符");
        let script = &args[index + 1..];
        assert_eq!(script[0], "shell");
        assert_eq!(Path::new(&script[1]), root.join("dx12-mount.sh"));
        let bundled = fs::read_to_string(&script[1])?;
        assert_eq!(bundled, include_str!("../dx12-mount.sh"));
        assert_eq!(Path::new(&script[5]), root.join("probe"));
        assert_eq!(script[6], "probe.exe");
        assert_eq!(script[16], kind);
        // 脚本末尾运行固定的降权自检，路径不要内嵌进 shell 源码。
        assert_eq!(&script[33..35], ["shell", "-ec"]);
        assert!(!script[35].contains(root.to_str().unwrap()));
        assert_eq!(Path::new(&script[37]), root.join("probe"));
        let runtime = root.join("runtime");
        assert_eq!(runtime.join("dxcompiler.dll").is_file(), overtone);
        assert_eq!(runtime.join("Mods").is_dir(), !overtone);
        assert!(!root.join("probe/d3d12.dll").try_exists()?);
    }
    Ok(())
}
