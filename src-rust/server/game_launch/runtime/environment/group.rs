//! 变量组以实际会话为准，游戏、加载器、安装标记和档案条件同时满足才写入。
use super::{Bridge, Env, Graphics, Group, HashSet, Inputs, Value, io, valid_name};
use crate::server::migoto::MigotoMode;

#[derive(Default)]
pub(in crate::server::game_launch::runtime) struct Scope<'a> {
    pub game: Option<&'a str>,
    pub loader: Option<&'a str>,
}

impl<'a> Scope<'a> {
    // 在环境查询和真实计划中复用同一选择。旧预览快照的身份来自已登记的导入器。
    pub(in crate::server::game_launch::runtime) fn selected(input: &'a Value, mode: Option<MigotoMode>) -> Self {
        let game = input["gameId"].as_str().or_else(|| input["migoto"]["gameId"].as_str());
        Self { game, loader: mode.map(MigotoMode::folder) }
    }
}

// 允许只按游戏或只按加载器限制变量。空列表和重复项容易遮蔽错误，不能当作通配。
fn valid_scope(list: &Option<Vec<String>>) -> bool {
    let mut seen = HashSet::new();
    list.as_ref()
        .is_none_or(|ids| !ids.is_empty() && ids.iter().all(|id| crate::server::game_install::manifest::valid_id(id) && seen.insert(id)))
}

// 识别不到游戏或加载器时，只有未设置该限制的共享规则可以执行。
fn includes(list: &Option<Vec<String>>, selected: Option<&str>) -> bool {
    list.as_ref().is_none_or(|ids| selected.is_some_and(|id| ids.iter().any(|candidate| candidate == id)))
}

impl Group {
    pub(super) fn valid(&self, template: &Value) -> bool {
        !self.rules.is_empty()
            && valid_scope(&self.games)
            && valid_scope(&self.loaders)
            && self.target.as_deref().is_none_or(valid_name)
            && self.when.iter().all(|test| test.valid(template))
    }

    pub(super) fn apply(
        &self,
        input: &Inputs<'_>,
        active: bool,
        (env, written, provenance, bridge): (&Env, &mut Env, &mut Value, &Bridge),
    ) -> io::Result<()> {
        for rule in &self.rules {
            // 组件禁用时也要报告没有设置默认值，便于消费者区分缺失字段和明确的关闭。
            let applied = active && rule.apply(input, (env, written, bridge))?;
            if let Some(marker) = &rule.marker {
                provenance[marker] = Value::Bool(applied);
            }
        }
        Ok(())
    }

    // 组件的启用条件仍由图形声明控制，范围命中也不能强行启用关闭的组件。
    pub(super) fn active(&self, input: &Inputs<'_>, graphics: &Graphics) -> bool {
        includes(&self.games, input.scope.game)
            && includes(&self.loaders, input.scope.loader)
            && self.target.as_ref().is_none_or(|name| input.target[name] == true)
            && self.when.iter().all(|test| test.matches(input.runtime))
            && graphics.enabled(&self.component, input.runtime)
    }
}
