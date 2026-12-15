//! 桌面桥接收严格观测以及业务写入前后值。没有本轮已核对的会话就不能接受写入凭据。
//! 启动握手可以登记尚无记录的来源；普通复查和实际关窗只能更新已有观测。
//! 准备与完成是独立回执，页面存储事务不跨进程持有索引锁。
use super::{
    RECOVERY_ORIGIN,
    identity::{Endpoint, Live, Origin, Profile, store},
    observation,
    payload::{Records, bad_record, read_json, validate},
    projection::{Projection, View, window_receipt},
    rebuild, unavailable,
};
use crate::server::metadata::{Snapshot, finish_batch, fixed::Store, groups, invalid, prepare_change, scan, session};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
};

// 空的前后值表示真实未保存/删除，不是请求宿主替换成默认值。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepare {
    role: String,
    before: Option<Value>,
    after: Option<Value>,
}

// change 可能为空：前后相同等无需新建回执的动作仍要核对实际读数。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finish {
    role: String,
    change: Option<String>,
    actual: Option<Value>,
}

/// 对照已发布位置、目录身份和脏会话，再分派请求，不接收外部指定的档案路径。
pub(in crate::server::metadata) fn command(args: &[OsString], input: impl Read, out: impl Write) -> io::Result<()> {
    let args = args.iter().map(|arg| arg.to_str().ok_or_else(bad_record)).collect::<io::Result<Vec<_>>>()?;
    let [action, id, address, rest @ ..] = args.as_slice() else {
        return Err(bad_record());
    };
    let reply = in_session(id, address, |mut command| command.dispatch(action, rest, input))?;
    serde_json::to_writer(out, &reply).map_err(Into::into)
}

// 业务入口只传入当前会话的标识；与页面握手共用档案验证和操作后的身份复查。
fn in_session<T>(id: &str, address: &str, run: impl FnOnce(Command<'_>) -> io::Result<T>) -> io::Result<T> {
    let origin = Origin::new(address)?;
    let store = store()?;
    let profile = Profile::current(&store)?;
    // 在读取请求正文前拒绝过期会话，避免旧页面提交观测或写入。
    check_session(&store.db, id)?;
    profile.require_binding(&store)?;
    let endpoint = Endpoint { origin: &origin, profile: &profile };
    let live = Live { endpoint, id };
    let reply = run(Command { live, store })?;
    profile.verify_handoff()?;
    Ok(reply)
}

// 布局会话一旦结束或被另一轮替换，旧页面的回执不能重新打开它。
pub(super) fn check_session(db: &rusqlite::Connection, id: &str) -> io::Result<()> {
    let active = scan::state::<String>(db, "sessionId")?;
    if active.as_deref() != Some(id) || !scan::state::<bool>(db, "dirty")?.unwrap_or(false) {
        return Err(invalid("Chromium 会话已改变"));
    }
    Ok(())
}

pub(super) struct Command<'a> {
    pub(super) live: Live<'a>,
    pub(super) store: Store,
}

#[derive(Clone, Copy)]
enum Phase {
    Start,
    Sample,
    Check,
    Close,
}

// 这些值决定何时允许建立来源、更新读数或结算回执，未知阶段一律拒绝。
impl Phase {
    fn from_argument(phase: &str) -> io::Result<Self> {
        match phase {
            "start" => Ok(Self::Start),
            "check" => Ok(Self::Check),
            "sample" => Ok(Self::Sample),
            "close" => Ok(Self::Close),
            _ => Err(bad_record()),
        }
    }
}

impl Command<'_> {
    fn dispatch(&mut self, action: &str, args: &[&str], input: impl Read) -> io::Result<Value> {
        // 参数形状也是协议的一部分，未知阶段和多余参数均在读取正文前拒绝。
        match (action, args) {
            ("browser-observe" | "browser-window", [phase]) => {
                let phase = Phase::from_argument(phase)?;
                let records = self.receive(input)?;
                let report = self.observe(phase, records)?;
                if action == "browser-window" { Ok(window_receipt(matches!(phase, Phase::Start), &report)) } else { Ok(report) }
            }
            ("browser-data", []) => self.desktop_data(self.receive(input)?),
            ("browser-prepare", []) => self.record_intent(self.receive(input)?),
            ("browser-finish", []) => self.finish(self.receive(input)?),
            _ => Err(bad_record()),
        }
    }

    fn receive<T: DeserializeOwned>(&self, input: impl Read) -> io::Result<T> {
        let request = read_json(input)?;
        // 等待读数时，档案位置或会话都可能已经改变。
        check_session(&self.store.db, self.live.id)?;
        self.live.endpoint.profile.require_binding(&self.store)?;
        self.live.endpoint.profile.verify_handoff()?;
        Ok(request)
    }

    fn observe(&mut self, phase: Phase, mut records: Records) -> io::Result<Value> {
        let endpoint = self.live.endpoint;
        records.validate()?;
        super::native::overlay(endpoint, &mut records)?;
        // 整份应用观测突然为空时保留旧读数和可信头，先退出当前档案再独占核对。
        if rebuild::empty_records(&records) && rebuild::has_lost_values(&self.store.db, endpoint.profile, Some(endpoint.origin.address))? {
            scan::save(&self.store.db, RECOVERY_ORIGIN, endpoint.origin.address)?;
            if matches!(phase, Phase::Sample) {
                return Ok(json!({"mode":"recovery", "profileNeedsRecovery":true}));
            }
            let report = scan::build(&self.store, scan::capture()?)?;
            let mut reply = session::publish(&mut self.store, &report)?;
            reply["profileNeedsRecovery"] = json!(true);
            return Ok(reply);
        }
        self.register(phase, &records)?;
        let closed = matches!(phase, Phase::Close);
        observation::save(&mut self.store, observation::Current { live: self.live, closed, records })?;
        // 可取消的检查只采样；不在检查取得发布许可前替换报告或结算可信头。
        if matches!(phase, Phase::Sample) {
            return Ok(json!({"mode":"normal"}));
        }
        self.report(phase)
    }

    // 新来源只在启动握手后建立基线，不能把复查或退出时的首次读数当作可信旧值。
    fn register(&mut self, phase: Phase, records: &Records) -> io::Result<()> {
        let endpoint = self.live.endpoint;
        let mut catalog = observation::origins(&self.store.db)?;
        if catalog.contains(endpoint.origin.address) {
            return Ok(());
        }
        if !matches!(phase, Phase::Start) {
            return Err(invalid("Chromium 来源尚未核对"));
        }
        let mut snapshot = Snapshot::default();
        let projection = Projection::new(endpoint.origin, Some(&self.store))?;
        projection.project(&mut snapshot, View { identity: &endpoint.profile.identity, records: records.clone() })?;
        endpoint.profile.verify_handoff()?;
        scan::seed(&mut self.store, &mut snapshot)?;
        catalog.insert(endpoint.origin.address.into());
        observation::save_origins(&self.store.db, catalog)
    }

    // 先存本轮读数，再和其他业务域的快照比较；关闭不把变化补写成回执。
    fn report(&mut self, phase: Phase) -> io::Result<Value> {
        let mut snapshot = scan::capture()?;
        let origin = self.live.endpoint.origin;
        if !matches!(phase, Phase::Close) {
            self.live.endpoint.profile.verify_handoff()?;
            groups::reconcile_where(&mut self.store, &mut snapshot, |kind, key| origin.owns(kind, key))?;
        }
        let report = scan::build(&self.store, snapshot)?;
        // 重启会换会话 ID；只交接确实阻断当前来源的差异，不把历史来源的未读当故障。
        let here = |r: &scan::Row| origin.owns(&r.kind, &r.key) || (r.kind == "browser" && r.key == origin.digest);
        let restricted = matches!(phase, Phase::Start) && report.rows.iter().any(|r| report.blocks(r) && here(r));
        if restricted {
            scan::save(&self.store.db, RECOVERY_ORIGIN, origin.address)?;
        }
        let mut reply = session::publish(&mut self.store, &report)?;
        if restricted {
            reply["profileNeedsRecovery"] = json!(true);
        }
        Ok(reply)
    }

    // 先登记规范化前后值，实际 Chromium 事务还未提交，可信头不能在这里推进。
    fn record_intent(&self, request: Prepare) -> io::Result<Value> {
        let (kind, key) = self.live.endpoint.origin.key(&request.role)?;
        self.require_writable(&request.role)?;
        for value in request.before.iter().chain(request.after.iter()) {
            validate(&request.role, value)?;
        }
        let change = prepare_change((kind, &key), request.before.as_ref(), request.after.as_ref())?;
        Ok(json!({"change":change}))
    }

    // 前端在事务完成后提供严格回读。只结算这一角色，不能顺带承认其他变化。
    fn finish(&mut self, request: Finish) -> io::Result<Value> {
        let (kind, key) = self.live.endpoint.origin.key(&request.role)?;
        if let Some(value) = &request.actual {
            validate(&request.role, value)?;
        }
        self.require_writable(&request.role)?;
        self.live.endpoint.profile.verify_handoff()?;
        finish_batch(request.change, &[(kind, &key, request.actual.as_ref())])?;
        // 可信头已结算后才更新缓存；缓存失败不能撤销已落地的页面事务。
        let edit = observation::RecordUpdate { live: self.live, role: &request.role, value: request.actual.as_ref() };
        observation::save_record(&mut self.store, edit)?;
        Ok(json!({"ok":true}))
    }

    // 会话有效不代表此角色可写，关窗标记和角色不可读状态还要单独检查。
    pub(super) fn require_writable(&self, role: &str) -> io::Result<()> {
        let required = scan::state::<String>(&self.store.db, RECOVERY_ORIGIN)?;
        if required.as_deref() == Some(self.live.endpoint.origin.address) || !observation::can_write(&self.store.db, self.live, role)? {
            return Err(unavailable());
        }
        Ok(())
    }
}

/// 文件夹导入由受控入口给出会话身份。不能使用页面的显示值决定发布目录。
pub(crate) fn auto_enable_on_import(session: &str, address: &str) -> io::Result<bool> {
    in_session(session, address, |command| command.import_enabled())
}
