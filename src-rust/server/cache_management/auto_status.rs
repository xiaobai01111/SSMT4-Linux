//! 最近一次后台轮次的回执。只有已完成的扫描号才可用于替换页面上的统计。
use serde::Serialize;
use std::io;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AutoStatus {
    enabled: bool,
    pub phase: &'static str,
    // 整轮包含最初盘点和可能的清理后重扫，执行号贯穿二者。
    pub operation_id: Option<String>,
    // 前端用此号读取不可变快照，避免将新状态配上旧的文件列表。
    pub scan_id: Option<String>,
    // 只有登记了真实删除批次才可读取其逐项进度。未超限的盘点仍拥有独立轮次号。
    pub clean_id: Option<String>,
    // 同一轮可由多个业务结算唤醒，目录路径不进入协议。
    pub triggers: Vec<&'static str>,
    pub issue: Option<String>,
}

impl Default for AutoStatus {
    fn default() -> Self {
        Self { enabled: false, phase: "idle", operation_id: None, scan_id: None, clean_id: None, triggers: Vec::new(), issue: None }
    }
}

impl AutoStatus {
    pub fn configured(enabled: bool) -> Self {
        Self { enabled, ..Self::default() }
    }

    pub fn begin(&mut self, id: String, triggers: Vec<&'static str>) {
        // 新轮次不得继承上次扫描号或失败原因。
        self.operation_id = Some(id);
        self.triggers = triggers;
        self.phase = "scanning";
        self.issue = None;
        self.scan_id = None;
        self.clean_id = None;
    }

    pub fn id(&self) -> io::Result<String> {
        self.operation_id.clone().ok_or_else(|| io::Error::other("自动清理缺少操作号"))
    }

    pub fn failed(&mut self, reason: String) {
        self.phase = "failed";
        self.issue = Some(reason);
    }
}
