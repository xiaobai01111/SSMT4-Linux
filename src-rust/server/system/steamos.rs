//! SteamOS 使用 os-release 的系统 ID 识别，设备型号、已安装客户端和发行版血统都不参与判定。

use super::{Detection, Distribution};

pub(super) fn detect(distro: &Detection<Distribution>) -> Detection<bool> {
    match distro {
        // ID=linux 是通用系统标识，不能区分 SteamOS 与其他 Linux 发行版。
        Detection::Detected(distro) => match distro.id.as_deref() {
            Some("steamos") => Detection::Detected(true),
            None | Some("" | "linux") => Detection::Unknown("缺少具体发行版 ID".into()),
            Some(_) => Detection::Detected(false),
        },
        // 身份来源不可用并不能证明操作系统不是 SteamOS。
        Detection::Unknown(reason) | Detection::Unavailable(reason) => Detection::Unknown(reason.clone()),
        // 保留 os-release 的读取或解析错误，调用方可以据此定位身份检测失败的原因。
        Detection::Error(error) => Detection::Error(error.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 公开的名称可由衍生发行版复用，因此判断应以机器可读 ID 为准。
    fn identity(id: Option<&str>) -> Detection<Distribution> {
        Detection::Detected(Distribution { id: id.map(str::to_owned), name: Some("SteamOS".into()), ..Default::default() })
    }

    #[test]
    fn uses_only_a_specific_distribution_identity() {
        assert_eq!(detect(&identity(Some("steamos"))), Detection::Detected(true));
        for other in ["arch", "holoiso", "bazzite"] {
            assert_eq!(detect(&identity(Some(other))), Detection::Detected(false));
        }
    }

    /// 来源损坏和来源缺失必须区分，普通 Linux 展示名也不能决定具体发行版。
    #[test]
    fn preserves_read_errors_and_unknown_identities() {
        assert!(matches!(detect(&identity(None)), Detection::Unknown(_)));
        assert!(matches!(detect(&identity(Some("linux"))), Detection::Unknown(_)));
        assert_eq!(detect(&Detection::Unavailable("缺失".into())), Detection::Unknown("缺失".into()));
        assert_eq!(detect(&Detection::Error("损坏".into())), Detection::Error("损坏".into()));
    }
}
