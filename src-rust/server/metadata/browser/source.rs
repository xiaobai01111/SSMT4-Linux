//! 普通窗口只检查档案内已登记的历史来源；目标与回读绑定同一活动会话和报告。
//! 完全失败保留上一次报告，部分读数只发布已经核验的角色。
//! 在线比较不授权覆盖；计划仍须在独占阶段重新核对原件。
use super::{
    PROFILE_PLAN, RECOVERY_ORIGIN, SOURCE_RECHECK, UNAVAILABLE, UNOBSERVED, capture,
    command::check_session,
    identity::{Endpoint, Live, Origin, Profile, store},
    observation::{self, SourceStatus, SourceUpdate},
    payload::{Records, bad_record, read_json, role_read_failed},
    projection::Projection,
    rebuild, unavailable,
};
use crate::server::{
    filesystem::{UserDirs, locations},
    metadata::{fixed::Store, scan, session, sql, witness::ObjectDirectory},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::{self, Read};

// 诊断只记录失败类别，错误正文可能引用私有文件或存储值。
pub(in crate::server::metadata) fn command(args: &[&str], input: impl Read) -> Value {
    match run(args, input) {
        Ok(reply) => reply,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => json!({"outcome":"busy"}),
        Err(error) => {
            log::debug!("Chromium 来源检查不可用：{}", error.kind());
            json!({"outcome":"unavailable"})
        }
    }
}

fn run(args: &[&str], input: impl Read) -> io::Result<Value> {
    let [action, id, digest, report_id] = args else { return Err(bad_record()) };
    if uuid::Uuid::parse_str(id).is_err() || ![digest, report_id].into_iter().all(|value| valid_digest(value)) {
        return Err(bad_record());
    }
    // 共享租约固定本轮布局，不尝试夺取正在使用的 Chromium 档案。
    let _lease = locations::storage_session(false)?;
    let mut store = store()?;
    let dirs = UserDirs::current()?;
    let profile = Profile::active(&dirs.data_dir(), &dirs.open_data_dir()?)?;
    // 公开摘要不是 URL：只反查实际登记、经过规范校验的地址。
    let catalog = observation::origins(&store.db)?;
    let origin =
        catalog.iter().filter_map(|address| Origin::new(address).ok()).find(|origin| origin.digest == *digest).ok_or_else(unavailable)?;
    let live = Live { endpoint: Endpoint { origin: &origin, profile: &profile }, id };
    Target { live, report_id }.reply(&mut store, action, input)
}

// 页面参数只允许规范的小写摘要；不能把任意字符串带入来源或报告查找。
fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

struct Target<'a> {
    live: Live<'a>,
    report_id: &'a str,
}

impl Target<'_> {
    fn reply(&self, store: &mut Store, action: &str, input: impl Read) -> io::Result<Value> {
        let cached = self.guard(&store.db, &store.objects)?;
        match action {
            "browser-source-target" => Ok(json!({"origin": self.live.endpoint.origin.address})),
            "browser-source-result" => {
                let records = read_json(input)?;
                // 等待上游物理回读时，当前会话及已展示报告可能已经改变。
                self.guard(&store.db, &store.objects)?;
                self.publish(store, &cached, records)
            }
            _ => Err(bad_record()),
        }
    }

    // 目标解析与最后发布都复用这些约束；旧报告本身不能授权打开档案。
    fn guard(&self, db: &Connection, objects: &ObjectDirectory) -> io::Result<Value> {
        check_session(db, self.live.id)?;
        let profile = self.live.endpoint.profile;
        profile.require_binding_in(db, objects)?;
        profile.verify_handoff()?;
        self.check_live_source(db)?;
        let cached = self.cached_report(db)?;
        // 实际观测状态必须与展示的缺测或部分失败相符。
        let status = observation::source_status(db, self.live)?;
        let rows = cached["items"].as_array().ok_or_else(unavailable)?;
        let candidates = rows.iter().filter(|row| self.matches(row, &status));
        for row in candidates {
            // 显示行必须对应仍在登记中的原代次，不能只凭旧缓存的键。
            let query = "SELECT EXISTS(SELECT 1 FROM heads WHERE kind=?1 AND key=?2 AND generation=?3 AND format=1)";
            let args = (row["kind"].as_str(), row["key"].as_str(), row["generation"].as_i64());
            let present = db.query_row(query, args, |row| row.get::<_, bool>(0)).map_err(sql)?;
            if present {
                return Ok(cached);
            }
        }
        Err(unavailable())
    }

    // 发现待维护的档案时，在线读数不能替代独占复核的证据。
    fn check_live_source(&self, db: &Connection) -> io::Result<()> {
        let Endpoint { origin, profile } = self.live.endpoint;
        if !capture::has_storage(profile)
            || !observation::origins(db)?.contains(origin.address)
            || scan::state::<String>(db, RECOVERY_ORIGIN)?.is_some()
            || scan::state::<Value>(db, PROFILE_PLAN)?.is_some()
        {
            return Err(unavailable());
        }
        Ok(())
    }

    // 不借用另一个会话的报告，也不把独占复核的证据替换成在线读数。
    fn cached_report(&self, db: &Connection) -> io::Result<Value> {
        let cached: Value = scan::state(db, "report")?.ok_or_else(unavailable)?;
        if cached["reportId"] != self.report_id
            || cached["sessionId"] != self.live.id
            || cached["offlineBrowser"] == true
            || !cached["browserProfileRebuild"].is_null()
        {
            return Err(unavailable());
        }
        Ok(cached)
    }

    fn matches(&self, row: &Value, status: &SourceStatus) -> bool {
        // 兼容升级前使用的通用缺测文案，仍要求本轮确实未观测。
        let origin = self.live.endpoint.origin;
        let (Some(kind), Some(key), Some(generation), Some(reason)) =
            (row["kind"].as_str(), row["key"].as_str(), row["generation"].as_i64(), row["reason"].as_str())
        else {
            return false;
        };
        if row["source"] != "trusted" || generation < 1 || origin.indexed_role(kind, key).is_err() {
            return false;
        }
        match status {
            SourceStatus::Unobserved => row["state"] == "runtime-pending" && matches!(reason, UNOBSERVED | SOURCE_RECHECK | UNAVAILABLE),
            SourceStatus::Partial => row["state"] == "unavailable" && role_read_failed(reason),
            SourceStatus::Ineligible => false,
        }
    }

    fn publish(&self, store: &mut Store, cached: &Value, mut records: Records) -> io::Result<Value> {
        records.validate()?;
        let Endpoint { origin, profile } = self.live.endpoint;
        // 在线读到整个来源为空时，不能将档案重置解释为全部已确认删除。
        let reset = rebuild::empty_records(&records) && rebuild::has_lost_values(&store.db, profile, Some(origin.address))?;
        Projection::new(origin, Some(store))?.protect_absence(&mut records);
        let partial = reset || !records.unreadable.is_empty();
        let source = SourceUpdate { live: self.live, records: (!reset).then_some(records) };
        // 更新整份比较而不跑启动/对账流程；其他来源继续消费原来的真实观测。
        let mut snapshot = scan::capture()?;
        snapshot.deferred.append(&mut snapshot.contended);
        session::carry_failures(&mut snapshot, cached);
        capture::replace_source(&mut snapshot, store, &source)?;
        let report = scan::build(store, snapshot)?;
        let changed = report.rows.iter().any(|row| {
            origin.owns(&row.kind, &row.key) && report.blocks(row) && matches!(row.state.as_str(), "added" | "changed" | "missing")
        });
        let recheck = Recheck::after_observation(reset, changed, partial);
        // 观测、报告和重查标记一起提交；计划与业务回执不属于这笔事务。
        let report = session::publish_browser_source(store, &report, |store, value| {
            observation::save_source(store, source, |db, objects| {
                self.guard(db, objects)?;
                recheck.save(db, origin.address)?;
                scan::save(db, "report", value)
            })
        })?;
        profile.verify_handoff()?;
        Ok(json!({"outcome": if partial { "partial" } else { "checked" }, "report": report}))
    }
}

enum Recheck {
    Offline,
    Online(bool),
    Unchanged,
}

impl Recheck {
    fn after_observation(reset: bool, changed: bool, partial: bool) -> Self {
        if reset {
            Self::Offline
        } else if changed || !partial {
            Self::Online(changed)
        } else {
            // 部分读数无法推翻已确认的差异。
            Self::Unchanged
        }
    }

    fn save(self, db: &Connection, address: &str) -> io::Result<()> {
        match self {
            Self::Offline => scan::save(db, RECOVERY_ORIGIN, address),
            Self::Online(changed) => observation::recheck(db, address, changed),
            Self::Unchanged => Ok(()),
        }
    }
}
