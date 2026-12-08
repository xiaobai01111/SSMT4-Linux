import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const tool = fileURLToPath(new URL('./quality-tool.sh', import.meta.url))
// 相同参数清单只改变调用约定，区分固定接口与可自行设计的接口。
const signature = '(a: i32, b: i32, c: i32, d: i32, e: i32) -> i32 { a + b + c + d + e }'
const reader = 'impl std::io::Read for Input { fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> { Ok(0) } }'
const ignored = 'fn read(file: &mut std::fs::File, out: &mut [u8]) { std::io::Read::read(file, out); }'
const cases = [
  ['callback.rs', 'parameter_count', true, `unsafe extern "C" fn callback${signature}`],
  ['ordinary.rs', 'parameter_count', false, `fn calculate${signature}`],
  ['rust-abi.rs', 'parameter_count', false, `extern "Rust" fn calculate${signature}`],
  // 声明和调用故意同一行，防止误把函数体里的失败也排除。
  ['reader.rs', 'error_handling', true, reader],
  ['ignored.rs', 'error_handling', false, ignored],
  ['reference.c', 'naming_convention', true, 'typedef struct stat FileStatus;'],
  ['reference.cpp', 'naming_convention', true, 'void use_state(const struct stat* info) {}'],
  ['definition.c', 'naming_convention', false, 'struct bad_name { int size; };'],
  ['forward.c', 'naming_convention', false, 'struct bad_name;'],
]

test('固定接口和类型引用不误报，实际不达标的代码仍被拒绝', () => {
  const root = mkdtempSync(join(tmpdir(), 'ssmt4-quality-'))
  try {
    // 走两套体检共用的安装入口，验证真正输出的指标而不是补丁文本。
    for (const [name, , , source] of cases) writeFileSync(join(root, name), `${source}\n`)
    const raw = execFileSync('sh', [tool, 'analyze', root, '--format', 'json'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] })
    const { files } = JSON.parse(raw)
    // 先确认指标存在，不能以漏扫或分析失败冒充不合格。
    for (const [name, metric, pass] of cases) {
      const score = files.find(file => file.path === name)?.metrics.find(item => item.name === metric)?.normalizedScore
      assert.equal(typeof score, 'number', `${name}: ${metric}`)
      assert.equal(score >= 95, pass, `${name}: ${metric} = ${score}`)
    }
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
