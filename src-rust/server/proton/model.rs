//! 远程目录同时提供界面数据和安装信息，输出到界面前移除下载字段。

use super::checksum::Checksum;
use serde::{Deserialize, Serialize};

/// 每个发行版单独记录查询状态，某个来源失败时仍可展示其旧版本。
#[derive(Deserialize, Serialize)]
pub(super) struct Family {
    pub id: String,
    pub name: String,
    // 旧快照缺少包类型时默认不可安装，返回页面前按活动清单重新标注。
    #[serde(default)]
    pub installable: bool,
    pub versions: Vec<Version>,
    pub error: Option<String>,
    // 秒级 UTC 时间由后端在成功拉取后写入，旧快照可以缺少此字段。
    #[serde(default, rename = "fetchedAt")]
    pub fetched_at: Option<i64>,
}

/// 发布清单可能只提供稳定的归档地址，安装时再读取独立的校验文件。
#[derive(Deserialize, Serialize)]
pub(super) struct Download {
    pub url: String,
    pub checksum: Option<Checksum>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Version {
    pub id: String,
    pub version: String,
    pub arch: String,
    pub source: String,
    // 来源显示名可以修改，冻结后用独立的稳定标识登记本次附件。
    #[serde(default, rename = "familyId", skip_serializing_if = "Option::is_none")]
    pub family_id: Option<String>,
    pub size: u64,
    // 自定义来源可能没有发布日期，界面将空值标为未知。
    #[serde(default)]
    pub published: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download: Option<Download>,
}

/// 安装请求获得归档地址和必需的校验摘要，二者与同一个附件绑定。
#[derive(Deserialize, Serialize)]
pub(super) struct Release {
    #[serde(flatten)]
    pub info: Version,
    pub url: String,
    pub checksum: Checksum,
}

impl Version {
    pub(super) fn into_release(mut self) -> Option<Release> {
        // 清单带有摘要时，安装可以直接复用该附件的元数据。
        let link = self.download.take()?;
        Some(Release { info: self, url: link.url, checksum: link.checksum? })
    }
}
