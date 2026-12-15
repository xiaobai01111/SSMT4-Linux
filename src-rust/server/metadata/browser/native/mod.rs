//! 桌面书签和导入偏好的写入由 Rust 持有。按已绑定的档案和来源分区，
//! 旧 Chromium 观测只在尚未切换的角色上作为迁移输入，原件始终保留。
mod edit;
mod storage;

use super::{
    command::{Command, check_session},
    observation,
    payload::{bad_record, validate},
    unavailable,
};
use crate::server::metadata::{finish_batch, prepare_change, receipts};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;
use storage::Record;

pub(super) use storage::{DIRECTORY, overlay, restore};

const BOOKMARKS: &str = "bookmarks";
const MODS: &str = "mod-preferences";

// 空 edit 表示读取。桌面操作只接受这两个角色，不允许指定本地键或文件。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    role: String,
    edit: Value,
}

impl Command<'_> {
    // 应用仍在运行也可能已切换档案，不能单凭 IPC 携带的会话编号写入。
    fn authorize_role(&self, role: &str) -> io::Result<()> {
        check_session(&self.store.db, self.live.id)?;
        self.live.endpoint.profile.require_binding(&self.store)?;
        self.live.endpoint.profile.verify_handoff()?;
        self.require_writable(role)
    }

    // 先核对本轮观测和可信代次。文件失踪、损坏和用户从未保存有不同的含义。
    fn baseline(&self, role: &str) -> io::Result<Record> {
        self.authorize_role(role)?;
        let endpoint = self.live.endpoint;
        let (kind, key) = endpoint.origin.key(role)?;
        let mut observed = observation::load(&self.store, endpoint, None)?.ok_or_else(unavailable)?;
        let value = observed.records.remove(role);
        if receipts::head(&self.store.db, kind, &key)? != receipts::fingerprint(value.as_ref())? {
            return Err(unavailable());
        }
        match storage::read(endpoint, role)? {
            Some(record) if record.document != value => Err(unavailable()),
            Some(record) => Ok(record),
            None => Ok(Record::legacy(value)),
        }
    }

    // 没有记录时才可使用首次导入策略；读取失败直接返回给导入入口。
    pub(super) fn import_enabled(&self) -> io::Result<bool> {
        let record = self.baseline(MODS)?;
        edit::preferences(&record)?["autoEnableOnImport"].as_bool().ok_or_else(bad_record)
    }

    pub(super) fn desktop_data(&mut self, request: Request) -> io::Result<Value> {
        let role = request.role.as_str();
        if !matches!(role, BOOKMARKS | MODS) {
            return Err(bad_record());
        }
        if request.edit.is_null() {
            return Ok(json!({"value":edit::view(role,&self.baseline(role)?)?}));
        }
        // 在写锁内重新读取版本。页面只发送增量，完整的新值由持锁的一方产生。
        self.authorize_role(role)?;
        let endpoint = self.live.endpoint;
        let directory = storage::lock(endpoint)?;
        let mut record = self.baseline(role)?;
        let before = record.document.clone();
        if let Some(reason) = edit::apply(&mut record, role, request.edit)? {
            return Ok(json!({"rejected":reason}));
        }
        let after = record.document.as_ref().ok_or_else(bad_record)?;
        validate(role, after)?;
        let (kind, key) = endpoint.origin.key(role)?;
        let change = prepare_change((kind, &key), before.as_ref(), Some(after))?;
        self.authorize_role(role)?;
        record.publish(endpoint, &directory, role)?;
        // 发布后的失败需向用户表明已保存，禁止自动重放新增书签。
        let confirmed = self.confirm_record(role, change, after).is_ok();
        Ok(json!({"value":edit::view(role,&record)?, "unprotected":!confirmed}))
    }

    // 数据已经原子替换。确认记录并更新本次会话，后续读写必须基于同一版本。
    fn confirm_record(&mut self, role: &str, change: Option<String>, value: &Value) -> io::Result<()> {
        self.authorize_role(role)?;
        let (kind, key) = self.live.endpoint.origin.key(role)?;
        finish_batch(change, &[(kind, &key, Some(value))])?;
        let update = observation::RecordUpdate { live: self.live, role, value: Some(value) };
        observation::save_record(&mut self.store, update)
    }
}
