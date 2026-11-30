//! 游戏与组件走同一下载中心。已登记或缓存已清理的游戏通过公共历史投影读取。

use super::{Center, DownloadJob};
use crate::server::game_install::{
    installer::Details,
    service::{Enqueued, GameStatus},
};
use std::io;

impl Center<'_> {
    pub(in super::super) fn game_status(&self, game: &str) -> io::Result<GameStatus> {
        self.games.status(game)
    }

    pub(in super::super) fn enqueue_game(&self, game: &str, key: (&str, &str)) -> io::Result<DownloadJob> {
        match self.games.enqueue(game, key)? {
            Enqueued::Active(row) => Ok(*row),
            // 已安装但外盘离线也没有重装授权；返回原任务，位置可用性由 game_status 报告。
            Enqueued::Installed(id) => self.snapshot(self.ledger()?.public(id)?),
        }
    }

    pub(in super::super) fn installer_details(&self, id: i64) -> io::Result<Details> {
        self.games.details(id)
    }

    // 校验、落盘与启动在有界客户端工作池内执行。
    // 监听和组件工人不等待第三方向导退出。
    pub(in super::super) fn confirm_installer(&self, id: i64, runtime_key: &str) -> io::Result<DownloadJob> {
        self.games.confirm(id, runtime_key)
    }
}
