//! 启动步骤保留原始 I/O 错误，由 App 将其归入 Core 的初始化错误。

use std::io::{self, Write};

pub(super) fn run() -> io::Result<()> {
    writeln!(io::stdout().lock(), "Hello, world!")
}
