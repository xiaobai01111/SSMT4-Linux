//! 先按游戏查 Mod，再用全局 ID 查询文件组，最后使用游戏内版本编号。
//! 列表和安装共用同一资格检查；显示过的附件不能跳过安装前校验。

use super::{
    Attachment, Details,
    api::{client, decimal, get},
    config::{Config, check_game, endpoint},
    invalid,
};
use serde::Deserialize;
use std::io;
use ureq::Agent;
use url::Url;

// 这里只限制压缩体积；文件数量、展开大小等由统一解包器限制。
const MAX_PACKED: u64 = 1024 * 1024 * 1024;

#[derive(Deserialize)]
struct Mod {
    #[serde(deserialize_with = "decimal")]
    id: u64,
    #[serde(deserialize_with = "decimal")]
    game_scoped_id: u64,
    name: String,
}

#[derive(Deserialize)]
struct FileGroup {
    // 此编号只在组及其版本列表之间对应，不是下载目标。
    #[serde(deserialize_with = "decimal")]
    id: u64,
    is_active: bool,
}

#[derive(Deserialize)]
struct Groups {
    mod_files: Vec<FileGroup>,
}

// 已删除、已归档及未来新增的类别，默认不能通过管理器安装。
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Category {
    Main,
    Update,
    Optional,
    Miscellaneous,
    #[serde(other)]
    Inactive,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
// 未通过或状态未知都不能展示为可安装。
enum Scan {
    Cleared,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub(super) struct Version {
    #[serde(deserialize_with = "decimal")]
    game_scoped_id: u64,
    file: FileIdentity,
    pub(super) name: String,
    category: Category,
    supports_mod_managers: bool,
    security_scan_status: Scan,
    pub(super) size_in_bytes: u64,
}

#[derive(Deserialize)]
struct FileIdentity {
    #[serde(deserialize_with = "decimal")]
    id: u64,
}

#[derive(Deserialize)]
struct Versions {
    versions: Vec<Version>,
}

impl Versions {
    fn eligible(self, group: u64) -> impl Iterator<Item = Version> {
        // 最小尺寸来自安装前的签名探测；仅有授权并不代表附件满足扫描条件。
        self.versions.into_iter().filter(move |row| {
            row.file.id == group
                && !matches!(row.category, Category::Inactive)
                && row.supports_mod_managers
                && matches!(row.security_scan_status, Scan::Cleared)
                && (8..=MAX_PACKED).contains(&row.size_in_bytes)
        })
    }
}

pub(in super::super) fn details(config: &Config, (game, item): (&str, u64), token: Option<&str>) -> io::Result<Details> {
    // 搜索可匿名；文件组和版本端点需要密钥。
    let token = token
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "查看 Nexus Mods 附件需要 API 密钥。"))?;
    let api = client(12);
    let catalogue = FileCatalogue { config, auth: (&api, token) };
    let (name, groups) = catalogue.groups((game, item), || Ok(()))?;
    // UI 只拿网页交互地址，不接触短时有效的 CDN 链接。
    let mut website = endpoint(&config.website_url, &[("{game}", game), ("{item}", &item.to_string())])?;
    let mut files = Vec::new();
    for result in groups {
        let (group, versions) = result?;
        // 保留各文件组的服务端顺序；组内仅过滤，不重新排序。
        files.extend(versions.eligible(group).map(|file| Attachment {
            id: file.game_scoped_id,
            name: file.name,
            size: file.size_in_bytes,
            url: file_website(&mut website, file.game_scoped_id),
        }));
    }
    Ok(Details { name, files })
}

fn file_website(website: &mut Url, file: u64) -> String {
    // 授权由网站交互完成；复用 URL 时必须先清掉上一项的文件选择。
    website.query_pairs_mut().clear().append_pair("tab", "files").append_pair("file_id", &file.to_string()).append_pair("nmm", "1");
    website.as_str().to_owned()
}

// 文件组与版本查询共享同一站点配置和认证会话。
pub(super) struct FileCatalogue<'a> {
    pub config: &'a Config,
    pub auth: (&'a Agent, &'a str),
}

impl FileCatalogue<'_> {
    fn groups<'a>(
        &'a self,
        (game, item): (&str, u64),
        mut checkpoint: impl FnMut() -> io::Result<()> + 'a,
    ) -> io::Result<(String, impl Iterator<Item = io::Result<(u64, Versions)>> + 'a)> {
        let Self { config, auth: (api, token) } = *self;
        check_game(game)?;
        let mod_url = endpoint(&config.details_url, &[("{game}", game), ("{item}", &item.to_string())])?;
        checkpoint()?;
        let item_data: Mod = get(api, &mod_url, token)?;
        // 必须先验证游戏内编号，再信任响应提供的全局 Mod ID。
        if item_data.game_scoped_id != item {
            return Err(invalid("Nexus Mods 条目编号与请求不符。"));
        }
        let files_url = endpoint(&config.files_url, &[("{item}", &item_data.id.to_string())])?;
        checkpoint()?;
        let groups: Groups = get(api, &files_url, token)?;
        // 延迟查询活跃文件组，单文件下载找到匹配后不再向其他组发请求。
        let versions = groups.mod_files.into_iter().filter(|group| group.is_active).map(move |group| {
            checkpoint()?;
            let url = endpoint(&config.versions_url, &[("{file}", &group.id.to_string())])?;
            let versions = get(api, &url, token)?;
            Ok((group.id, versions))
        });
        Ok((item_data.name, versions))
    }

    // 将懒迭代和版本模型留在文件域，传输层只得到核对过的一项。
    pub(super) fn attachment(
        &self,
        (game, item, file): (&str, u64, u64),
        checkpoint: impl FnMut() -> io::Result<()>,
    ) -> io::Result<(String, Version)> {
        let (name, groups) = self.groups((game, item), checkpoint)?;
        Ok((name, select_version(groups, file)?))
    }
}

fn select_version(groups: impl Iterator<Item = io::Result<(u64, Versions)>>, file: u64) -> io::Result<Version> {
    // 不跳过组查询错误，否则会把网络故障误报为附件不存在。
    for result in groups {
        let (group, versions) = result?;
        let selected = versions.eligible(group).find(|version| version.game_scoped_id == file);
        if let Some(version) = selected {
            return Ok(version);
        }
    }
    Err(invalid("Nexus Mods 附件不属于此 Mod，或已不可下载。"))
}

#[cfg(test)]
mod tests {
    use super::super::tests::config;
    use super::*;
    use serde_json::json;

    fn version_fixture() -> serde_json::Result<Versions> {
        // 所有版本故意使用同一个全局 ID，并排放置各类不合格版本。
        let row = |id, group, category, scan, managers, size| {
            json!({
                "id": "7318625073361", "game_scoped_id": id, "file": { "id": group },
                "name": "Display title without archive suffix",
                "category": category, "security_scan_status": scan,
                "supports_mod_managers": managers, "size_in_bytes": size
            })
        };
        serde_json::from_value(json!({ "versions": [
            row("77", "43", "main", "cleared", true, 1024),
            row("79", "42", "archived", "cleared", true, 1024),
            row("80", "42", "main", "quarantined", true, 1024),
            row("81", "42", "main", "cleared", false, 1024),
            row("82", "42", "main", "cleared", true, MAX_PACKED + 1),
            row("83", "42", "optional", "cleared", true, 1024)
        ] }))
    }

    #[test]
    fn scoped_version_selection_checks_group_status_and_size() -> io::Result<()> {
        // 全局编号不能替代游戏内编号；不可安装的版本也必须像不存在一样拒绝。
        for id in [77, 79, 80, 81, 82, 83, 7318625073361] {
            let result = select_version(std::iter::once(Ok((42, version_fixture()?))), id);
            assert_eq!(result.ok().map(|file| file.game_scoped_id), (id == 83).then_some(83));
        }
        Ok(())
    }

    #[test]
    fn website_file_url_does_not_retain_previous_selection() -> io::Result<()> {
        // 两次复用同一 URL，第二次只允许保留当前文件的选择参数。
        let mut website = endpoint(&config().website_url, &[("{game}", "skyrim"), ("{item}", "42")])?;
        assert!(file_website(&mut website, 83).ends_with("?tab=files&file_id=83&nmm=1"));
        assert!(file_website(&mut website, 84).ends_with("?tab=files&file_id=84&nmm=1"));
        Ok(())
    }
}
