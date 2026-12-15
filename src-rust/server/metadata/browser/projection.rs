//! 把指定来源的严格读数映射到审核报告。未观测或不可读的项目绝不生成删除证据。
//! 只有报告需要的见证和角色进入快照，来源内部状态留在 Chromium 观测层。
//! 可信头和在途准备都可能指出一个待比较的键，因此必须取并集。
use super::{
    identity::{BOOKMARKS, DRAFT, MODS, Origin},
    payload::Records,
};
use crate::server::metadata::{Item, Snapshot, fixed::Store, sql};
use rusqlite::{Row, params};
use serde_json::{Value, json};
use std::io;

pub(super) struct Projection<'a> {
    origin: &'a Origin<'a>,
    known: Vec<Known>,
}

struct Known {
    role: String,
    kind: String,
    key: String,
}

// 一个投影只消费同一来源的查询结果，不与其他档案或 origin 合并。
impl<'a> Projection<'a> {
    pub(super) fn new(origin: &'a Origin<'a>, store: Option<&Store>) -> io::Result<Self> {
        let known = store.map(|store| query_keys(store, origin)).transpose()?.unwrap_or_default();
        Ok(Self { origin, known })
    }

    // 部分读数只允许提交实际读到的值，不能把一并缺失的键当成删除证据。
    pub(super) fn protect_absence(&self, records: &mut Records) {
        if !records.unreadable.is_empty() {
            for known in &self.known {
                if !records.records.contains_key(&known.role) && !records.blocked(&known.role) {
                    records.unreadable.insert(known.role.clone());
                }
            }
        }
    }

    /// 尚无单项可列时仍保留来源级故障，不能靠空列表报告一致。
    pub(super) fn unavailable(self, snapshot: &mut Snapshot, issue: Unavailable) {
        if self.known.is_empty() {
            issue.add(snapshot, ("browser".into(), self.origin.digest.clone()));
        }
        for Known { kind, key, .. } in self.known {
            issue.add(snapshot, (kind, key));
        }
    }

    /// 已知且不受阻挡的键即使没有现场值，也有目录身份作为删除见证。
    pub(super) fn project(self, snapshot: &mut Snapshot, view: View) -> io::Result<()> {
        for known in self.known {
            known.project(snapshot, &view);
        }
        project_failures(snapshot, self.origin, &view.records)?;
        for (role, value) in view.records.records {
            let (kind, key) = self.origin.key(&role)?;
            let kind = kind.to_owned();
            snapshot.witnesses.insert((kind.clone(), key.clone()), view.identity.into());
            snapshot.items.push(Item { kind, key, value });
        }
        Ok(())
    }
}

/// 目录代次只供比较，不作为路径或任何写入指令。
pub(super) struct View<'a> {
    pub identity: &'a str,
    pub records: Records,
}

pub(super) struct Unavailable {
    pub reason: String,
    pub deferred: bool,
}

impl Unavailable {
    // 延迟项只表示未能读取；身份已变等可确证的故障不是临时延迟。
    fn add(&self, snapshot: &mut Snapshot, key: (String, String)) {
        if self.deferred {
            snapshot.deferred.insert(key.clone());
        }
        snapshot.issues.push((key.0, key.1, self.reason.clone()));
    }
}

// 已知角色全都要过通配阻挡，即使页面没办法枚举损坏的那条记录。
impl Known {
    fn project(self, snapshot: &mut Snapshot, view: &View<'_>) {
        if view.records.blocked(&self.role) {
            snapshot.issues.push((self.kind, self.key, view.records.reason(&self.role).into()));
        } else {
            snapshot.witnesses.insert((self.kind, self.key), view.identity.into());
        }
    }
}

// 明确列出的坏角色可能没有可信头，仍需要向用户说明不能恢复的原因。
fn project_failures(snapshot: &mut Snapshot, origin: &Origin<'_>, records: &Records) -> io::Result<()> {
    for role in &records.unreadable {
        let (kind, key) = issue_key(origin, role)?;
        snapshot.issues.push((kind.into(), key, records.reason(role).into()));
    }
    snapshot.issues.sort_unstable();
    snapshot.issues.dedup();
    Ok(())
}

// 通配项无业务键，不构造可以提交给恢复执行器的角色。
fn issue_key(origin: &Origin<'_>, role: &str) -> io::Result<(&'static str, String)> {
    match role {
        "*" | "draft:*" => Ok(("browser", origin.digest.clone())),
        role => origin.key(role),
    }
}

// 待结算回执的键也需要参与比较；只查可信头会漏掉中断后尚未提交的写入。
fn query_keys(store: &Store, origin: &Origin<'_>) -> io::Result<Vec<Known>> {
    const KEYS: &str = "SELECT kind,key FROM heads WHERE kind IN (?1,?2,?3) AND (key=?4 OR substr(key,1,65)=?4||':')
         UNION SELECT kind,key FROM receipts WHERE kind IN (?1,?2,?3) AND (key=?4 OR substr(key,1,65)=?4||':')";
    let mut query = store.db.prepare(KEYS).map_err(sql)?;
    let keys = query.query_map(params![BOOKMARKS, MODS, DRAFT, origin.digest], index_key).map_err(sql)?;
    let mut known = Vec::new();
    for row in keys {
        let (kind, key) = row.map_err(sql)?;
        if let Ok(role) = origin.indexed_role(&kind, &key) {
            known.push(Known { role, kind, key });
        }
    }
    Ok(known)
}

fn index_key(row: &Row<'_>) -> rusqlite::Result<(String, String)> {
    let kind = row.get(0)?;
    let key = row.get(1)?;
    Ok((kind, key))
}

// 桌面观测只接收当前来源的授权和提示，不把完整恢复报告或其他档案的条目传给窗口。
pub(super) fn window_receipt(startup: bool, report: &Value) -> Value {
    let restricted = report["profileNeedsRecovery"] == true;
    let mut reply = json!({"mode":if restricted{"recovery"}else{"normal"}});
    // 仅首轮握手能要求关闭当前窗口并使用隔离档案；后续读数只更新报告。
    if startup && restricted {
        reply["restart"] = json!(true);
    }
    // 其他业务域的差异只提醒用户，不触发当前 Chromium 档案隔离。
    if !restricted && report["mode"] == "recovery" {
        reply["needsAttention"] = json!(true);
    }
    // 首轮握手沿用完整报告的复查资格，已要求切换档案的窗口不能再发起后台检查。
    if startup && !restricted && report["resourcePending"] == true {
        reply["resourcePending"] = json!(true);
    }
    reply
}

#[cfg(test)]
mod window_tests {
    use super::*;

    #[test]
    fn separates_local_recovery_and_startup_resource_contention() {
        let report = json!({"mode":"normal","resourcePending":true,"private":"private"});
        // 启动后复查不重复建立资源轮询，私有字段永不进入回执。
        assert_eq!(window_receipt(true, &report), json!({"mode":"normal","resourcePending":true}));
        assert_eq!(window_receipt(false, &report), json!({"mode":"normal"}));
        // 真实异常仅提醒，不进行后台重试；档案隔离则优先重启。
        let blocked = json!({"mode":"recovery","resourcePending":false});
        let isolated = json!({"mode":"recovery","profileNeedsRecovery":true,"resourcePending":true});
        for startup in [true, false] {
            assert_eq!(window_receipt(startup, &blocked), json!({"mode":"normal","needsAttention":true}));
            let expected = if startup { json!({"mode":"recovery","restart":true}) } else { json!({"mode":"recovery"}) };
            assert_eq!(window_receipt(startup, &isolated), expected);
        }
    }
}
