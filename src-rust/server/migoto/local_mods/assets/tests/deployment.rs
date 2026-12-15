//! 在隔离环境模拟清单切换，检查资源页、运行模式与撤销共用相同任务。

use super::*;

fn publish_old_receipt(root: &Path, id: &str) -> anyhow::Result<()> {
    let created = fs::create_dir_all(root);
    created.with_context(|| format!("创建临时部署根 {}", root.display()))?;
    let parent = File::open(root)?;
    crate::server::migoto::ownership::stage(&parent, id, |ready| {
        fixture(&descriptor(ready), "deployment.json", r#"{"importerId":"old-importer"}"#)
    })?;
    let state = reply("read", Value::Null)?;
    let importers = state["importers"].as_array().context("读取导入器能力")?;
    // 手动安装的 ProjectBunny 不可获得一个实际并未登记的下载来源。
    let zenless = importers.iter().find(|row| row["gameId"] == "zenless").context("绝区零导入器")?;
    assert_eq!(zenless["capabilities"][0]["workspace"], "dx11");
    assert_eq!(zenless["capabilities"][1]["workspace"], "dx12");
    assert_eq!(zenless["capabilities"][1]["dependencies"], json!([{"role":"projectbunny","version":"v1.3.28"}]));
    assert_eq!(zenless["staleDeployments"], json!(["dx11"]));
    Ok(())
}

#[test]
fn deployment_disappearing_mapping_keeps_only_verified_removal() -> anyhow::Result<()> {
    isolated("deployment::deployment_disappearing_mapping_keeps_only_verified_removal", || {
        let data = UserDirs::current()?.data_dir();
        let database = Database::open_at(&database_path(&data)?)?;
        // 使用原始十进制任务号贯穿快照与撤销，不能在途中转换为浮点值。
        let id = "9007199254740993";
        let task = data.join("Game").join(id);
        managed(database.read_connection()?, &task, "Body")?;
        drop(database);
        // 正式发布签发独立所有权凭据，故意让旧回执的导入器与新清单不同。
        let root = data.join("3DMigoto");
        publish_old_receipt(&root, id)?;
        let retired = || json!({"gameId":"zenless","taskId":id,"mode":"dx11"});
        assert!(call_assets("undeploy-retired", retired()).is_err());
        // 同一游戏改用仅支持 DX11 的普通导入器，原 DX12 入口必须失效。
        let sources =
            SOURCES.replace("game_id = \"zenless\"", "game_id = \"new-game\"").replace("game_id = \"other\"", "game_id = \"zenless\"");
        let manifest = "resource/3DMigoto/sources.toml";
        fixture(&data, manifest, &sources)?;
        assert!(call_assets(OPEN, json!({"game":"zenless","task":id,"workspace":"dx12"})).is_err());
        assert_eq!(reply(OPEN, json!({"game":"zenless","task":id,"workspace":"dx11"}))?["path"], json!(task.join(ACTIVE)));
        // 映射完全移除后，旧入口只能凭三项一致的目标撤销，还必须持有游戏租约。
        fixture(&data, manifest, &sources.replace("game_id = \"zenless\"", "game_id = \"other\""))?;
        assert_eq!(reply("read", Value::Null)?["retiredDeployments"], json!([retired()]));
        for (field, value) in [("gameId", "other"), ("taskId", "42"), ("mode", "dx12"), ("importer", "old-importer")] {
            let mut wrong = retired();
            wrong[field] = json!(value);
            assert!(call_assets("undeploy-retired", wrong).is_err());
        }
        assert!(call_assets("undeploy-retired", json!(["zenless", id, "dx11"])).is_err());
        // 正在运行的游戏仍需原部署，失败的请求不能移除其任何文件。
        let lease = guard::game("zenless")?;
        assert_eq!(call_assets("undeploy-retired", retired()).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(lease);
        assert!(root.join(id).is_dir());
        let after = reply("undeploy-retired", retired())?;
        assert!(!after.as_object().context("清理回执应携带完整快照")?.contains_key("retiredDeployments"));
        assert!(!root.join(id).exists());
        assert!(task.join(ACTIVE).is_dir());
        // 只有同名目录却没有签发记录，不能凭数据库任务号删除它。
        fixture(&root, &format!("{id}/keep.txt"), "foreign")?;
        assert!(call_assets("undeploy-retired", retired()).is_err());
        assert!(root.join(id).join("keep.txt").is_file());
        Ok(())
    })
}
