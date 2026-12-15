//! 安装回执只展示当前游戏环境策略中可独立投影的变量。

use super::{Env, Inputs, Policy, Scope, Value, json, policy};
use std::io;

// 调用者已进入游戏自己的资源作用域，读取与启动相同的策略。
pub(in crate::server::game_launch) fn literal_rules(game: &str, flag: &str, runtime: &Value) -> io::Result<Env> {
    project(policy()?, (game, flag), runtime)
}

fn project(policy: &Policy, (game, flag): (&str, &str), runtime: &Value) -> io::Result<Env> {
    let target = json!({(flag):true});
    // 加载器与路径由启动准备阶段落实，预览不假定具体工具或前缀。
    let scope = Scope { game: Some(game), loader: None };
    let input = Inputs { runtime, scope, target: &target, files: &Value::Null };
    let mut written = Env::new();
    let inherited = Env::new();
    // 只投影这个安装标志的变量，常规运行设置和继承环境不随回执传输。
    let groups = policy.groups.iter().filter(|group| group.target.as_deref() == Some(flag));
    let rules = groups.filter(|group| group.active(&input, &policy.graphics)).flat_map(|group| &group.rules);
    // 同名变量按声明次序覆盖，使用和启动时相同的条件判断及写入逻辑。
    for rule in rules.filter(|rule| rule.previewable()) {
        rule.apply(&input, (&inherited, &mut written, &policy.bridge))?;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::game_launch::runtime::environment::{Group, defaults};
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Fixture {
        groups: Vec<Group>,
    }

    // 用新变量名和取值验证预览可移植。父环境、加载器和运行时字段无需读取。
    const GROUPS: &str = r#"
[[groups]]
target = "fixtureFlag"
games = ["preview-fixture"]
rules = [
  { keys = ["DEVICE_MODE"], value = { type = "text", text = "portable" } },
  { keys = ["FROM_SETTING"], value = { type = "field", path = "/steamAppId" } },
  { keys = ["FROM_HOST"], ifAbsent = true, value = { type = "text", text = "fallback" } },
  { keys = ["APPEND_HOST"], append = ":", value = { type = "text", text = "suffix" } },
]
[[groups]]
target = "fixtureFlag"
loaders = ["preview-loader"]
rules = [{ keys = ["FROM_LOADER"], value = { type = "text", text = "loader" } }]
[[groups]]
target = "otherFlag"
rules = [{ keys = ["OTHER_FLAG"], value = { type = "text", text = "other" } }]
"#;

    #[test]
    fn projects_only_declared_literals_for_the_game_and_flag() -> io::Result<()> {
        let mut policy: Policy = crate::distribution::runtime("environment")?;
        let fixture: Fixture = toml::from_str(GROUPS).map_err(io::Error::other)?;
        policy.groups = fixture.groups;
        let runtime = defaults()?;
        // 样例只替换规则组；安装、渲染器与其它策略仍通过生产校验。
        policy.validate_with(runtime, &|_| true)?;
        let projected = project(&policy, ("preview-fixture", "fixtureFlag"), runtime)?;
        assert_eq!(projected, Env::from([("DEVICE_MODE".to_owned(), "portable".to_owned())]));
        // 未选中的游戏、安装标志及加载器不得把其他值带进当前回执。
        assert!(project(&policy, ("other-game", "fixtureFlag"), runtime)?.is_empty());
        assert!(project(&policy, ("preview-fixture", "unusedFlag"), runtime)?.is_empty());
        Ok(())
    }
}
