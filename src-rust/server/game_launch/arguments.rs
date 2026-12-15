//! 启动参数是字面量序列，不交给 shell。保存时只分词，启动时才绑定所选组件的目录。
use regex::Regex;
use serde::Serialize;
use std::{collections::BTreeMap, io, sync::LazyLock};

#[derive(Debug, Default, Serialize, PartialEq)]
pub(super) struct Arguments {
    pub wrap: Vec<String>,
    pub args: Vec<String>,
}

// 与旧配置的 ECMAScript 空白集合一致，包括不换行空格和 BOM。
fn whitespace(c: char) -> bool {
    c == '\u{feff}' || (c != '\u{85}' && c.is_whitespace())
}

// 单引号内所有字符原样保留，双引号中只需要处理引号和反斜杠。
fn escapable(quote: Option<char>, c: char) -> bool {
    match quote {
        Some('"') => matches!(c, '"' | '\\'),
        Some(_) => false,
        None => whitespace(c) || matches!(c, '"' | '\'' | '\\'),
    }
}

// 引号只影响分词边界。相邻的引号段和普通字符仍属于同一个参数。
fn word(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> io::Result<String> {
    let mut quote = None;
    let mut text = String::new();
    while let Some(c) = chars.next() {
        if step(c, &mut quote, (chars, &mut text)) {
            break;
        }
    }
    if quote.is_some() {
        return Err(invalid("启动参数存在未闭合的引号。"));
    }
    Ok(text)
}

// 只由未引用的空白结束当前词，转义符可消费下一个字符。
fn step(c: char, quote: &mut Option<char>, (chars, text): (&mut std::iter::Peekable<std::str::Chars<'_>>, &mut String)) -> bool {
    match c {
        c if *quote == Some(c) => *quote = None,
        '"' | '\'' if quote.is_none() => *quote = Some(c),
        c if quote.is_none() && whitespace(c) => return true,
        // Windows 路径里的普通反斜杠属于参数本身。
        '\\' if chars.peek().is_some_and(|&next| escapable(*quote, next)) => {
            text.push(chars.next().expect("已确认存在转义字符"));
        }
        _ => text.push(c),
    }
    false
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

impl Arguments {
    // 分词不读取运行环境，允许用户在安装前编辑配置。
    pub(super) fn tokenize(source: &str) -> io::Result<Self> {
        Self::split(source, true)
    }

    // 附加参数总是传给游戏，不能在这个位置再次声明包装程序。
    pub(super) fn extra(source: &str) -> io::Result<Vec<String>> {
        Ok(Self::split(source, false)?.args)
    }

    fn split(source: &str, wrapper: bool) -> io::Result<Self> {
        let mut chars = source.chars().peekable();
        let mut tokens = Vec::new();
        while chars.peek().is_some() {
            // 先排除词间空白，保留用户用引号指定的空字符串。
            if chars.next_if(|c| whitespace(*c)).is_none() {
                tokens.push(word(&mut chars)?);
            }
        }
        Self::separate(tokens, wrapper)
    }

    // 不能用 wrap 是否为空判断重复分隔符，首个词本身就可能是分隔符。
    fn separate(mut tokens: Vec<String>, wrapper: bool) -> io::Result<Self> {
        let mut markers = tokens.iter().enumerate().filter(|(_, s)| *s == "%command%");
        let Some((index, _)) = markers.next() else {
            return Ok(Self { args: tokens, wrap: Vec::new() });
        };
        if !wrapper {
            return Err(invalid("3DMigoto 附加参数不能包含 %command%。"));
        }
        if markers.next().is_some() {
            return Err(invalid("启动参数只能包含一个 %command%。"));
        }
        let args = tokens.split_off(index + 1);
        tokens.truncate(index);
        Ok(Self { args, wrap: tokens })
    }

    pub(super) fn expand(&mut self, declared: impl Fn(&str) -> bool, mut lookup: impl FnMut(&str) -> Option<String>) -> io::Result<()> {
        // 展开长度按整条命令累计，避免重复引用长路径耗尽内存。
        let mut remaining = 16 * 1024 * 1024usize;
        let mut paths = BTreeMap::new();
        let mut resolve = |name: &str| {
            // 一次计划内同名占位符始终使用首次解析的目录。
            let path = paths
                .entry(name.to_owned())
                .or_insert_with(|| lookup(name))
                .as_deref()
                .filter(|path| !path.is_empty())
                .ok_or_else(|| invalid("启动参数引用了当前未使用的运行环境目录。"))?;
            remaining = remaining.checked_sub(path.len()).ok_or_else(|| invalid("启动回执超过限制。"))?;
            Ok(path.to_owned())
        };
        for arg in self.wrap.iter_mut().chain(&mut self.args) {
            expand_word(arg, &declared, &mut resolve)?;
        }
        Ok(())
    }
}

// 只匹配已声明的目录。普通环境变量、未知名称和 shell 语法都是字面量。
fn expand_word(arg: &mut String, declared: &impl Fn(&str) -> bool, resolve: &mut impl FnMut(&str) -> io::Result<String>) -> io::Result<()> {
    static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]{0,127})\}").expect("运行目录占位符"));
    let mut cursor = 0;
    let mut output = String::new();
    let declared_tokens = PLACEHOLDER.captures_iter(arg.as_str()).filter(|capture| declared(&capture[1]));
    for capture in declared_tokens {
        let token = capture.get(0).expect("完整占位符");
        let path = resolve(&capture[1])?;
        // 路径中出现的占位符、空格和引号不再触发二次展开或分词。
        output.push_str(&arg[cursor..token.start()]);
        output.push_str(&path);
        cursor = token.end();
    }
    // 没有替换时保留原参数，尤其是空参数或只包含字面量的文本。
    if cursor > 0 {
        output.push_str(&arg[cursor..]);
        *arg = output;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_arguments_and_wrapper_boundary() -> io::Result<()> {
        let mut args = Arguments::tokenize(r#"mangohud '%command%' "${GAME_DIR}/a b" "$HOME" "" a\ b 'C:\My File' a"b"'c' "\"" "#)?;
        args.expand(|key| key == "GAME_DIR", |key| (key == "GAME_DIR").then(|| "/Game/${PREFIX}/$foo".into()))?;
        assert_eq!(args.wrap, ["mangohud"]);
        assert_eq!(args.args, ["/Game/${PREFIX}/$foo/a b", "$HOME", "", "a b", r"C:\My File", "abc", "\""]);
        assert_eq!(Arguments::tokenize("\u{feff} \t'a'\u{3000}b")?.args, ["a", "b"]);
        Ok(())
    }

    // 两侧共享缓存，但包装程序与游戏参数的边界不能变化。
    #[test]
    fn repeated_directories_share_one_resolution() -> io::Result<()> {
        let mut calls = 0;
        let mut args = Arguments::tokenize("${PREFIX}/helper %command% ${PREFIX}")?;
        args.expand(
            |key| key == "PREFIX",
            |_| {
                calls += 1;
                Some("/a b".into())
            },
        )?;
        assert_eq!(calls, 1);
        assert_eq!(args.wrap, ["/a b/helper"]);
        assert_eq!(args.args, ["/a b"]);
        Ok(())
    }

    #[test]
    fn malformed_arguments_and_unbound_paths_fail() -> io::Result<()> {
        for input in ["unfinished'", "\"unfinished", "%command% '%command%'", "a %command% %command%"] {
            assert!(Arguments::tokenize(input).is_err(), "{input}");
        }
        let mut parsed = Arguments::tokenize("${PROTON_DIR} %command%")?;
        assert!(parsed.expand(|key| key == "PROTON_DIR", |_| None).is_err());
        Ok(())
    }
}
