//! 前置、注册表与清理共用同一个步骤执行入口；游戏专属环境只在最终命令上合并。
use super::super::{monitor, open_existing, query};
use super::{Report, Stage, bridge, errno, execution, invalid};
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::Path,
};

// 所有阶段复用同一份失败映射，脚本输出不进入业务回执。
fn failure(request: Value) -> io::Error {
    match execution::inspect("execution-failure", &request) {
        Ok(Value::String(message)) => io::Error::other(message),
        _ => invalid(),
    }
}

// 脚本可以改变目录，因此保持同一份受检目录描述符直至创建固定的 pfx 链接。
fn prefix(files: &Value) -> io::Result<()> {
    let path = files["prefix"].as_str().ok_or_else(invalid)?;
    let directory = open_existing(Path::new(path))?;
    let info = directory.metadata()?;
    // 设备号和 inode 可能超过 JS 的安全整数范围，沿用文本协议。
    let request =
        json!({"prefix":path,"entryInPrefix":files["entryInPrefix"],"device":info.dev().to_string(),"inode":info.ino().to_string()});
    if execution::inspect("execution-prefix", &request)? == true {
        rustix::fs::symlinkat(".", &directory, "pfx")?;
    }
    Ok(())
}

// 前置步骤成功后通知持有 DX11 租约的宿主。该通道不接收任何待写入的文件内容。
fn ready(bridge: &Value) -> io::Result<()> {
    let root = Path::new(bridge["runtimeDir"].as_str().ok_or_else(invalid)?);
    let socket = UnixStream::connect(root.join("ready.sock")).map_err(|_| io::Error::other("无法取得 DX11 会话配置。"))?;
    let reply: Value = serde_json::from_reader(socket.take(65536))?;
    if reply["ready"] == true {
        return Ok(());
    }
    Err(io::Error::other(reply["error"].as_str().unwrap_or("无法取得 DX11 会话配置。").to_owned()))
}

// 挂载在组外完成；DX11 则要等前缀注册表初始化完毕后才能确定编译器环境。
fn bind(plan: &mut Value) -> io::Result<()> {
    let env = if plan["dx12"].is_object() {
        plan["gameEnv"].take()
    } else if plan["bridge"].is_object() {
        let mut bound = bridge::inspect("dx11-bind", plan)?;
        plan["command"] = bound["command"].take();
        bound["env"].take()
    } else {
        return Ok(());
    };
    if let Some(values) = env.as_object() {
        plan["env"].as_object_mut().ok_or_else(invalid)?.extend(values.clone());
    }
    Ok(())
}

impl Report {
    fn spawn_error(&mut self, error: io::Error) -> io::Error {
        // 创建失败没有可供判断的 stderr，保留系统提供的短类别。
        self.category = errno(&error);
        failure(json!({"failure":"spawn"}))
    }

    fn script(&mut self, step: &Value, plan: &Value) -> io::Result<()> {
        let result = monitor::script(step, plan).map_err(|e| self.spawn_error(e))?;
        if result.status == 0 {
            return Ok(());
        }
        self.category = result.category;
        Err(failure(json!({"failure":step["failure"],"status":result.status})))
    }

    pub(super) fn steps(&mut self, steps: Value, plan: &Value, target: &Value) -> io::Result<()> {
        // 每一步先记下所属阶段，停止时回执不会误报成后续命令的错误。
        for step in steps.as_array().ok_or_else(invalid)? {
            self.stage = Some(serde_json::from_value(step["stage"].clone())?);
            match step["action"].as_str() {
                Some("files") => {
                    // 前置脚本可能替换导入目录的入口，启动前沿用原路径解析器重验。
                    query::resolve(&json!({"target":target,"profile":plan["config"]}))?;
                }
                Some("ready") => ready(&plan["bridge"])?,
                Some("prefix") => prefix(&plan["files"])?,
                None => self.script(step, plan)?,
                _ => return Err(invalid()),
            }
        }
        Ok(())
    }

    pub(super) fn payload(&mut self, mut input: Value) -> io::Result<()> {
        // 先报告声明问题，避免把日志规则错误归为创建进程失败。
        monitor::validate_logging(&input["diagnostics"])?;
        let mut plan = input["plan"].take();
        let target = &input["target"];
        // 真实启动与只读审查使用相同的步骤顺序，不能在这里再拼接脚本。
        let request = json!({"pre":input["pre"],"proton":plan["proton"],"bridge":plan["bridge"].is_object(),
            "dx12":plan["dx12"].is_object(),"importRoot":target["importRoot"]});
        self.steps(execution::inspect("execution-plan", &request)?, &plan, target)?;
        self.stage = Some(Stage::Spawn);
        bind(&mut plan)?;
        // 只有进程已经创建且取得退出状态时才清除阶段，非零退出不重复报告创建失败。
        let result = monitor::game(&mut plan, &input["diagnostics"], target).map_err(|e| self.spawn_error(e))?;
        self.counts = result.counts;
        self.stage = None;
        if result.status == 0 {
            return Ok(());
        }
        // 向错误映射传递最小的版本和路由证据，不暴露配置内容。
        let bridge = plan["bridge"].as_object().map(|_| {
            let data = &plan["bridge"];
            json!({"publisherBody":!data["publisherBody"].is_null(),"backend":data["config"]["backend"],"schemaVersion":data["config"]["schemaVersion"]})
        });
        Err(failure(json!({"failure":"payload","status":result.status,"umu":plan["proton"]["umu"].is_string(),
            "umuImportFailed":result.umu_import_failed,"bridge":bridge})))
    }
}
