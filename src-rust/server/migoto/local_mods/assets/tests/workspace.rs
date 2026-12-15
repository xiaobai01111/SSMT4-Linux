//! 用同一任务的不同渲染模式核对目录归属、旧文件保留和下载回执。

use super::*;

#[test]
fn mode_workspace_checks_its_mode_without_migrating() -> anyhow::Result<()> {
    isolated("workspace::mode_workspace_checks_its_mode_without_migrating", || {
        let data = UserDirs::current()?.data_dir();
        let mut db = database(&data)?;
        let id = "9007199254740993";
        let task = data.join("Game").join(id);
        let target = ("zenless", id);
        // 模式检查必须能借用已持有写锁的连接，不重新打开业务库。
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        managed(&tx, &task, "Body")?;
        fixture(&task, "Mod/model/a.ini", MOD_INI)?;
        // 所有模式都只占用任务根下的 Mod。
        for (folder, blocked) in [("mOd", [true; 4]), ("Mods", [false; 4]), ("ShaderFixes", [false; 4]), ("ModDX12", [false; 4])] {
            tx.execute("UPDATE game_installations SET folder=?1 WHERE game_id='zenless'", [folder])?;
            save_managed_receipt(&tx, &task)?;
            check_workspace_modes(&tx, target, blocked)?;
        }
        // 预检保持只读，准备 DX11 也不接管已有的其他目录。
        assert!(!task.join(ACTIVE).exists());
        assert!(!task.join(".Mod").exists());
        assert!(!task.join(DX12).exists());
        assert_eq!(fs::read_to_string(task.join("Mod/model/a.ini"))?, MOD_INI);
        tx.execute("UPDATE game_installations SET folder='Body' WHERE game_id='zenless'", [])?;
        save_managed_receipt(&tx, &task)?;
        prepare_workspace(
            &mode_workspace(&tx, target, MigotoMode::try_from("dx11".to_owned()).unwrap())?,
            MigotoMode::try_from("dx11".to_owned()).unwrap(),
        )?;
        assert!(task.join(ACTIVE).is_dir());
        assert_eq!(fs::read_to_string(task.join("Mod/model/a.ini"))?, MOD_INI);
        Ok(())
    })
}

fn check_workspace_modes(db: &Connection, target: (&str, &str), blocked: [bool; 4]) -> anyhow::Result<()> {
    // 三种 DX12 协议共用一个目录，检查时仍逐一验证每种协议。
    let modes = [
        MigotoMode::try_from("dx11".to_owned()).unwrap(),
        MigotoMode::try_from("wwmi-dx12".to_owned()).unwrap(),
        MigotoMode::try_from("dx12".to_owned()).unwrap(),
        MigotoMode::try_from("zzmidx12".to_owned()).unwrap(),
    ];
    for (mode, blocked) in modes.into_iter().zip(blocked) {
        let workspace = mode_workspace(db, target, mode);
        if blocked {
            assert_body_conflict(&workspace.unwrap_err());
        } else {
            drop(workspace?);
        }
    }
    Ok(())
}

fn install_candidate(task: &Path, target: (&str, &str, ModWorkspace), job: i64) -> anyhow::Result<()> {
    let archive = ArchivePackage::downloaded(("candidate".into(), "Example".into(), job), (mod_zip()?, ArchiveFormat::Zip));
    install_archive(target, archive, || Ok(()))?;
    // 同时核对 API 和目录实体，避免发布与恢复都误用同一个默认路径。
    assert!(archive_published(target, "candidate", job)?);
    assert!(task.join(&target.2.layout()?.disabled).join("candidate.disable/.ssmt4-mod.json").is_file());
    Ok(())
}

#[test]
fn separate_packages_without_task_settings() -> anyhow::Result<()> {
    isolated("workspace::separate_packages_without_task_settings", || {
        let data = UserDirs::current()?.data_dir();
        let database = Database::open_at(&database_path(&data)?)?;
        let id = "9007199254740993";
        let dx11 = ("zenless", id, ModWorkspace::Dx11);
        let dx12 = ("zenless", id, ModWorkspace::Dx12);
        let task = data.join("Game").join(id);
        managed(database.read_connection()?, &task, "Body")?;
        drop(database);
        // 旧版读取和分配请求都必须在访问任务前拒绝，不能创建默认目录。
        assert!(call_assets("mod-workspace", json!({"game":"zenless","task":id})).is_err());
        assert!(call_assets("mod-workspace", json!({"game":"zenless","task":id,"workspace":"dx12"})).is_err());
        assert!(!task.join("Mod").exists());

        // 同名附件可分别安装，发布回执不能跨渲染目录或跨任务编号匹配。
        install_candidate(&task, dx11, 101)?;
        assert!(!task.join("Mod/.config").exists());
        // 已有损坏配置不再参与工作区准备。升级不能覆盖、迁移或删除玩家留下的旧文件。
        let previous = "Mod/.config/config.json";
        let damaged = r#"{"workspace":"dx11""#;
        fixture(&task, previous, damaged)?;
        install_candidate(&task, dx12, 102)?;
        assert!(!archive_published(dx12, "candidate", 101)?);
        let change = |action| {
            reply(
                "mods",
                json!({"game":"zenless","task":id,"workspace":"dx12",
                    "operation":{"kind":"change","ids":["package:candidate"],"action":action}}),
            )
        };
        // 启停只改变目录，卸载才移除该模式的回执。另一份附件和历史文件应保留。
        assert_eq!(change("enable")?[0]["relativePath"], "Mod/DX12/Mods/candidate");
        assert!(archive_published(dx12, "candidate", 102)?);
        assert_eq!(change("disable")?[0]["relativePath"], "Mod/DX12/Mods/.Mods/candidate.disable");
        assert_eq!(change("uninstall")?, json!([]));
        assert!(!archive_published(dx12, "candidate", 102)?);
        assert!(archive_published(dx11, "candidate", 101)?);
        assert_eq!(fs::read_to_string(task.join(previous))?, damaged);
        assert!(!task.join("Mod/.config/config.toml").exists());
        // 着色器资源属于工作区，不随单个包的卸载而回收。
        for mode in ["DX11", "DX12"] {
            assert!(task.join("Mod").join(mode).join("ShaderFixes").is_dir());
        }
        Ok(())
    })
}
