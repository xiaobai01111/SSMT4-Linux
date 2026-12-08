//! 移除终端指令与不可见方向控制，保留普通文本的换行和制表符。

#[derive(Clone, Copy)]
enum State {
    Text,
    Escape,
    Sequence,
    // OSC 和其他控制串共享 ST；escaped 只标记紧邻的 ESC。
    String { osc: bool, escaped: bool },
}

pub(super) fn has_controls(value: &str) -> bool {
    value.chars().any(|ch| !visible(ch))
}

// 没有控制字符的常见路径不修改原始分配。
pub(super) fn strip(value: &mut String) {
    if !has_controls(value) {
        return;
    }
    let mut state = State::Text;
    value.retain(|ch| {
        let (next, keep) = step(state, ch);
        state = next;
        keep
    });
}

// 普通文本和终端协议解析分开，取消一个控制指令不会泄出其参数。
fn step(state: State, ch: char) -> (State, bool) {
    use State::*;
    match state {
        Text => plain(ch),
        Escape => (escape(ch), false),
        Sequence => (sequence(ch), false),
        String { osc, escaped } => (control_string(osc, escaped, ch), false),
    }
}

// C1 和传统 ESC 都可启动控制序列；只保留普通可见字符。
fn plain(ch: char) -> (State, bool) {
    use State::*;
    let next = match ch {
        '\u{1b}' => Escape,
        '\u{9b}' => Sequence,
        '\u{9d}' => String { osc: true, escaped: false },
        '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => String { osc: false, escaped: false },
        _ => return (Text, visible(ch)),
    };
    (next, false)
}

// ESC 的中间字节可连续出现，直到指令动作或序列开头。
fn escape(ch: char) -> State {
    use State::*;
    match ch {
        '[' => Sequence,
        ']' => String { osc: true, escaped: false },
        'P' | 'X' | '^' | '_' => String { osc: false, escaped: false },
        ' '..='/' => Escape,
        _ => Text,
    }
}

// CSI 的尾字节为 ASCII @ 到 ~；参数与中间字节都不输出。
fn sequence(ch: char) -> State {
    match ch {
        '\u{1b}' => State::Escape,
        '@'..='~' => State::Text,
        _ => State::Sequence,
    }
}

// OSC 可能携带 URL、剪贴板或文件名；它还允许未转义的 BEL 提前结束。
fn control_string(osc: bool, escaped: bool, ch: char) -> State {
    if ends_string(osc, escaped, ch) {
        return State::Text;
    }
    State::String { osc, escaped: ch == '\u{1b}' }
}

// ST 有 C1 单字节和 ESC 反斜线两种形式。
fn ends_string(osc: bool, escaped: bool, ch: char) -> bool {
    ch == '\u{9c}' || (escaped && ch == '\\') || (osc && !escaped && ch == '\u{7}')
}

// 单行编码会转义回车、换行和制表符；方向控制不能进入显示文本。
fn visible(ch: char) -> bool {
    matches!(ch, '\r' | '\n' | '\t')
        || (!ch.is_control()
            && !matches!(ch,
                '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{2069}' | '\u{feff}'
            ))
}
