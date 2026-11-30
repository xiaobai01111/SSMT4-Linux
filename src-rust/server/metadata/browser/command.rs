//! 桌面桥接收严格观测以及业务写入前后值。没有本轮已核对的会话就不能接受写入凭据。
//! 启动握手可以登记尚无记录的来源；普通复查和实际关窗只能更新已有观测。
//! 准备与完成是独立回执，页面存储事务不跨进程持有索引锁。
use super::{
    identity::{Endpoint, Live, Origin, Profile, store},
    observation,
    payload::{Records, bad_record, read_json, validate},
    projection::{Projection, View},
    unavailable,
};
use crate::server::metadata::{Snapshot, finish_batch, fixed::Store, groups, invalid, prepare_change, roots, scan, session};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::Path,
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
    let origin = Origin::new(address)?;
    let store = store()?;
    let (data, _) = roots()?;
    let profile = Profile::locate(&data)?;
    // 在读取请求正文前拒绝过期会话，避免旧页面提交观测或写入。
    check_session(&store, id)?;
    profile.check_binding(&data, &store)?;
    let live = Live { endpoint: Endpoint { origin: &origin, profile: &profile }, id };
    let mut command = Command { data: &data, live, store };
    let reply = command.dispatch(action, rest, input)?;
    serde_json::to_writer(out, &reply).map_err(Into::into)
}

// 布局会话一旦结束或被另一轮替换，旧页面的回执不能重新打开它。
fn check_session(store: &Store, id: &str) -> io::Result<()> {
    let active = scan::state::<String>(&store.db, "sessionId")?;
    if active.as_deref() != Some(id) || !scan::state::<bool>(&store.db, "dirty")?.unwrap_or(false) {
        return Err(invalid("Chromium 会话已改变"));
    }
    Ok(())
}

struct Command<'a> {
    data: &'a Path,
    live: Live<'a>,
    store: Store,
}

#[derive(Clone, Copy)]
enum Phase {
    Start,
    Check,
    Close,
}

enum Action {
    Observe(Phase),
    RecordIntent,
    Finish,
}

impl Action {
    // 参数形状也是协议的一部分；检查阶段不能由任意字符串冒充。
    fn from_arguments(action: &str, args: &[&str]) -> io::Result<Self> {
        match (action, args) {
            ("browser-observe", ["start"]) => Ok(Self::Observe(Phase::Start)),
            ("browser-observe", ["check"]) => Ok(Self::Observe(Phase::Check)),
            ("browser-observe", ["close"]) => Ok(Self::Observe(Phase::Close)),
            ("browser-prepare", []) => Ok(Self::RecordIntent),
            ("browser-finish", []) => Ok(Self::Finish),
            _ => Err(bad_record()),
        }
    }
}

impl Command<'_> {
    fn dispatch(&mut self, action: &str, args: &[&str], input: impl Read) -> io::Result<Value> {
        match Action::from_arguments(action, args)? {
            Action::Observe(phase) => self.observe(phase, read_json(input)?),
            Action::RecordIntent => self.record_intent(read_json(input)?),
            Action::Finish => self.finish(read_json(input)?),
        }
    }

    fn observe(&mut self, phase: Phase, records: Records) -> io::Result<Value> {
        let endpoint = self.live.endpoint;
        records.validate()?;
        self.register(phase, &records)?;
        // 库里的首次来源登记先于普通观测发布；失败不允许后续页面写得出回执。
        endpoint.profile.bind(self.data, &self.store)?;
        let closed = matches!(phase, Phase::Close);
        observation::save(&mut self.store, observation::Current { live: self.live, closed, records })?;
        self.report(closed)
    }

    // 新来源只在启动握手后建立基线，不能把复查或退出时的首次读数当作可信旧值。
    fn register(&mut self, phase: Phase, records: &Records) -> io::Result<()> {
        let endpoint = self.live.endpoint;
        let mut catalog = observation::origins(&self.store)?;
        if catalog.contains(endpoint.origin.address) {
            return Ok(());
        }
        if !matches!(phase, Phase::Start) {
            return Err(invalid("Chromium 来源尚未核对"));
        }
        let mut snapshot = Snapshot::default();
        let projection = Projection::new(endpoint.origin, Some(&self.store))?;
        projection.project(&mut snapshot, View { identity: &endpoint.profile.identity, records: records.clone() })?;
        scan::seed(&mut self.store, &mut snapshot, true)?;
        catalog.insert(endpoint.origin.address.into());
        observation::save_origins(&self.store, catalog)
    }

    // 先存本轮读数，再和其他业务域的快照比较；关闭不把变化补写成回执。
    fn report(&mut self, closed: bool) -> io::Result<Value> {
        let snapshot = scan::capture()?;
        if !closed {
            let origin = self.live.endpoint.origin;
            groups::reconcile_where(&mut self.store, &snapshot, |kind, key| origin.owns(kind, key))?;
        }
        let report = scan::build(&self.store, snapshot)?;
        session::publish(&mut self.store, &report)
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
        finish_batch(request.change, &[(kind, &key, request.actual.as_ref())])?;
        // 可信头已结算后才更新缓存；缓存失败不能撤销已落地的页面事务。
        let edit = observation::RecordUpdate { live: self.live, role: &request.role, value: request.actual.as_ref() };
        observation::save_record(&mut self.store, edit)?;
        Ok(json!({"ok":true}))
    }

    // 会话有效不代表此角色可写，关窗标记和角色不可读状态还要单独检查。
    fn require_writable(&self, role: &str) -> io::Result<()> {
        if !observation::can_write(&self.store.db, self.live, role)? {
            return Err(unavailable());
        }
        Ok(())
    }
}
