//! 游戏库只提供受验证的来源。安装任务持有自己的正文、容器和发布收据，不修改来源目录。

pub(crate) mod archive;
pub(crate) mod container_logs;
pub(crate) mod deploy;
pub(crate) mod guard;
pub(crate) mod installed_metadata;
pub(crate) mod installer;
pub(crate) mod layout;
pub(crate) mod manifest;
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
pub(crate) use service::cache_scan;
