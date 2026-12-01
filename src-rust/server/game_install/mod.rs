//! 游戏库只提供受验证的来源。安装任务持有自己的正文、容器和发布收据，不修改来源目录。

pub(crate) mod archive;
pub(crate) mod container_logs;
pub(crate) mod deploy;
mod external_update;
pub(crate) mod guard;
pub(crate) mod imports;
pub(crate) mod installed_metadata;
pub(crate) mod installer;
pub(crate) mod layout;
pub(crate) mod manifest;
pub(crate) mod prefix_launcher;
pub(crate) mod progress;
pub(crate) mod registry;
pub(crate) mod retire;
pub(crate) mod rules;
pub(crate) mod service;
pub(crate) mod task_record;
pub(crate) mod transfer;
// 维护只消费成功登记和相应的磁盘收据，不能从缓存编号或用户配置取得删除权。
pub(crate) mod uninstall;
pub(crate) mod verification;
// 下载子任务与编号分配只借更新介质凭据，不能调用正文发布。
pub(crate) use external_update::{Media as ExternalUpdateMedia, media_high_water};
pub(crate) use imports::recovery as import_recovery;
pub(crate) use service::cache_scan;
pub(crate) use service::{check_external_update_idle, check_external_update_relocation};
