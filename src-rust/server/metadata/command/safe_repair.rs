use super::{Observation, locations, required, session};
use serde_json::Value;
use std::io;

pub(super) fn run() -> io::Result<Value> {
    let outcome = match publish() {
        Ok(outcome) => outcome,
        Err(error) => session::repair::Outcome::Unavailable { report: session::disabled(&error.to_string())? },
    };
    Ok(serde_json::to_value(outcome)?)
}

fn publish() -> io::Result<session::repair::Outcome> {
    // 必须已有可信库；安全修复不会为缺失库新建可信基线。
    let mut store = required()?;
    locations::observe(|exclusive| {
        // 只消费已有浏览器观测，不启动档案进程或写入新的观测。
        let source = Observation { browser_available: true, exclusive };
        session::repair::publish(&mut store, |store| source.snapshot(store))
    })
}
