//! 资源类型限定安装位置与收据，版本标识只在该类型内部有效。

// 资源类型由命令及套接字入口决定，页面参数不能指定任意库路径。
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Proton,
    Dxvk,
    Vkd3d,
}

impl Kind {
    pub fn directory(self) -> &'static str {
        match self {
            Self::Proton => "proton",
            Self::Dxvk => "dxvk",
            Self::Vkd3d => "vkd3d",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Proton => "Proton",
            Self::Dxvk => "DXVK",
            Self::Vkd3d => "VKD3D",
        }
    }

    // 模板目录沿用已发布的大小写约定，与安装目录分开命名。
    pub fn config(self) -> &'static str {
        match self {
            Self::Proton => "Proton",
            Self::Dxvk => "Dxvk",
            Self::Vkd3d => "Vkd3d",
        }
    }

    // 手工复制另一类运行库的收据不会授予当前库的卸载权限。
    pub fn marker(self) -> &'static str {
        match self {
            Self::Proton => ".ssmt4-proton.toml",
            Self::Dxvk => ".ssmt4-dxvk.toml",
            Self::Vkd3d => ".ssmt4-vkd3d.toml",
        }
    }
}
