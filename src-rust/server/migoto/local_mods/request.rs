//! 工作区键决定本地 Mod 的操作协议；请求从登记表取得加载器和目录能力。
use super::{MigotoMode, ModWorkspace, Protocol, invalid, overtone, run_common};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use std::io::{self, Read, Write};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    game: String,
    task: String,
    workspace: WorkspaceTarget,
    // 先确定工作区能力，再用对应类型解码正文并拒绝该协议不支持的字段。
    operation: Box<RawValue>,
}

// 通用工作区保留原存档键，原生库用注册表中的加载器键定位。
pub(super) enum WorkspaceTarget {
    Common(ModWorkspace),
    Loader(MigotoMode),
}

impl<'de> Deserialize<'de> for WorkspaceTarget {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let id = String::deserialize(decoder)?;
        // 旧键仍优先匹配原工作区。读取失败不能解释为加载器键或落入其他目录。
        if let Some(workspace) = ModWorkspace::lookup(&id).map_err(Error::custom)? {
            return Ok(Self::Common(workspace));
        }
        MigotoMode::try_from(id).map(Self::Loader).map_err(Error::custom)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FolderImport {
    pub(super) path: String,
    // 档案可能已关闭。无须读取浏览器偏好的库仍可使用原生选择器提供的路径。
    session: Option<String>,
    origin: Option<String>,
}

impl FolderImport {
    pub(super) fn context(&self) -> io::Result<(&str, &str)> {
        self.session.as_deref().zip(self.origin.as_deref()).ok_or_else(|| invalid("Mod 导入偏好缺少有效的桌面档案。"))
    }
}

pub(in crate::server::migoto) fn run(input: impl Read, out: impl Write) -> io::Result<()> {
    let Request { game, task, workspace, operation } = read_request(input)?;
    let payload = operation.get();
    match workspace {
        WorkspaceTarget::Common(api) => run_common((&game, &task, api), serde_json::from_str(payload)?, out),
        WorkspaceTarget::Loader(mode) if mode.protocol() == Protocol::Native => {
            overtone::run((&game, &task, mode), serde_json::from_str(payload)?, out)
        }
        _ => Err(invalid("未知的 Mod 工作区。")),
    }
}

pub(super) fn read_request<T: DeserializeOwned>(input: impl Read) -> io::Result<T> {
    // 字节上限与 Electron 的对象预算分别约束 stdin 和渲染进程输入。
    let mut bytes = Vec::new();
    input.take(65_537).read_to_end(&mut bytes)?;
    if bytes.len() > 65_536 {
        return Err(invalid("Mod 请求过长。"));
    }
    if bytes.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
        return Err(invalid("Mod 请求必须是具名对象。"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::from)
}
