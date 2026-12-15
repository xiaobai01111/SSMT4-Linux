//! 依据本次冻结的文件路径追加容器挂载范围。
use super::super::{environment, path, windows_path};
use crate::server::migoto::registry::Mount;
use serde_json::{Map, Value, json};
use std::{
    io,
    path::{Path, PathBuf},
};

type Env = Map<String, Value>;

// 私有挂载命令只接受宿主生成的目录。即使资源改变键名，权限仍由相同路径角色限定。
pub(super) struct SessionPaths<'a> {
    all: &'a Value,
    root: &'a Path,
    original: &'a Value,
    native: &'a Value,
}

impl<'a> SessionPaths<'a> {
    pub(super) fn new(plan: &'a Value) -> Self {
        Self { all: plan, root: path(&plan["root"]), original: &plan["original"], native: &plan["overtone"] }
    }

    fn managed(&self) -> bool {
        self.original["reshade"].is_object()
    }

    pub(super) fn use_declared_overrides(&self) -> bool {
        !self.original.is_object() || self.managed()
    }

    fn client(&self) -> &Value {
        // 已登记的官方客户端可在游戏正文目录外，缺少该字段时共享正文。
        let official_client = self.original.get("client");
        official_client.unwrap_or(&self.all["body"])
    }

    fn visible(&self) -> Vec<&Path> {
        // 原版核心与工作区可能分属不同磁盘，分别登记只读目录。
        let core = &self.original["core"];
        if core.is_object() {
            vec![self.root, path(&core["root"]), path(&core["mods"]), path(&core["shaders"])]
        } else {
            vec![path(&self.all["directory"])]
        }
    }

    pub(super) fn apply(&self, env: &mut Env, keys: &environment::Bridge, mount: &Mount) -> io::Result<()> {
        let containers = self.all["umu"] == true;
        // 以下共享参数供容器解释。普通 Wine 进程无需额外的目录映射。
        if containers {
            env.insert(keys.install.clone(), self.client().clone());
            append_paths(env, &keys.read, &self.visible());
        }
        // 插件宿主数据与版本库使用不同的会话根，各自保留原有写入范围。
        if self.managed() {
            let addon = mount.addon.as_ref().ok_or_else(|| io::Error::other("加载器未声明插件宿主布局。"))?;
            Self::state(env, (&keys.addon, &keys.write), (self.root.join(&addon.state), containers.then_some(&[][..])));
        }
        if self.native.is_object() {
            let native = mount.native.as_ref().ok_or_else(|| io::Error::other("加载器未声明原生库布局。"))?;
            let library = self.native.get("library").filter(|_| containers).map(path);
            let share = library.as_ref().map(std::slice::from_ref);
            Self::state(env, (&keys.library, &keys.write), (self.root.join(&native.state), share));
        }
        Ok(())
    }

    fn state(env: &mut Env, (variable, writable): (&str, &str), (state, share): (PathBuf, Option<&[&Path]>)) {
        // 插件读取 Wine 路径，而容器共享列表保留主机路径。
        env.insert(variable.to_owned(), json!(windows_path(&state)));
        if let Some(folders) = share {
            let combined: Vec<_> = std::iter::once(state.as_path()).chain(folders.iter().copied()).collect();
            append_paths(env, writable, &combined);
        }
    }
}

fn append_paths(env: &mut Env, key: &str, folders: &[&Path]) {
    // 继承的共享目录保持在前。只追加资源组给出的实际路径，保留用户原有的挂载顺序。
    let inherited = env.get(key).and_then(Value::as_str);
    let parts = inherited.into_iter().chain(folders.iter().filter_map(|path| path.to_str()));
    env.insert(key.to_owned(), json!(parts.filter(|value| !value.is_empty()).collect::<Vec<_>>().join(":")));
}
