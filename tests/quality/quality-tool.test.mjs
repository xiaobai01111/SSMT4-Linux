import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const tool = fileURLToPath(new URL('./quality-tool.sh', import.meta.url))
const check = fileURLToPath(new URL('./check-quality.sh', import.meta.url))
// 相同参数清单只改变调用约定，区分固定接口与可自行设计的接口。
const signature = '(a: i32, b: i32, c: i32, d: i32, e: i32) -> i32 { a + b + c + d + e }'
const reader = 'impl std::io::Read for Input { fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> { Ok(0) } }'
const ignored = 'fn read(file: &mut std::fs::File, out: &mut [u8]) { std::io::Read::read(file, out); }'
const propagated = 'fn verify() -> io::Result<()> {\nprintln!("校验"); File::open(\n"source",\n).map_err(io::Error::other)?;\n(&File::open("archive")?).read(&mut [0])?;\nOk(())\n}'
// 外层 open 已传播，但作为路径参数的代码块仍有一个未处理的调用。
const mixed = 'fn verify() -> std::io::Result<()> { std::fs::File::open({ std::fs::File::open("ignored"); "checked" })?; Ok(()) }'
// 等待外层 Promise 不会等待独立的调用，同一行也只消除实际传播的那一处。
const awaited = 'async function verify() {\nawait mkdir("legacy");\nassert.deepEqual(await fs.readdir(\n"legacy"\n), []);\nawait execute("flock");\n}'
const awaitedTyped = 'async function verify(): Promise<void> { await jobs.execute("checked"); }'
const unawaited = 'async function verify() { await jobs.execute("checked"); jobs.execute("ignored"); }'
const nestedUnawaited = 'async function verify() { await Promise.resolve({ ignored: jobs.execute("ignored") }); }'
const cases = [
  ['callback.rs', 'parameter_count', true, `unsafe extern "C" fn callback${signature}`],
  ['ordinary.rs', 'parameter_count', false, `fn calculate${signature}`],
  ['rust-abi.rs', 'parameter_count', false, `extern "Rust" fn calculate${signature}`],
  // 声明和调用故意同一行，防止误把函数体里的失败也排除。
  ['reader.rs', 'error_handling', true, reader],
  ['ignored.rs', 'error_handling', false, ignored],
  ['propagated.rs', 'error_handling', true, propagated],
  ['mixed.rs', 'error_handling', false, mixed],
  ['awaited.mjs', 'error_handling', true, awaited],
  ['awaited.ts', 'error_handling', true, awaitedTyped],
  ['unawaited.mjs', 'error_handling', false, unawaited],
  ['nested-unawaited.ts', 'error_handling', false, nestedUnawaited],
  ['reference.c', 'naming_convention', true, 'typedef struct stat FileStatus;'],
  ['reference.cpp', 'naming_convention', true, 'void use_state(const struct stat* info) {}'],
  ['definition.c', 'naming_convention', false, 'struct bad_name { int size; };'],
  ['forward.c', 'naming_convention', false, 'struct bad_name;'],
]

test('修正语法误报后，实际不达标的代码仍被拒绝', () => {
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

test('独立验收保留两套原始报告，按各自结果退出', t => {
  const cwd = mkdtempSync(join(tmpdir(), 'ssmt4-quality-'))
  t.after(() => rmSync(cwd, { recursive: true, force: true }))
  const source = join(cwd, 'example.rs')
  writeFileSync(source, `// 打开和读取失败均传播给调用者。\n${propagated}\n`)
  const run = (...args) => spawnSync('sh', [check, ...args], { cwd, encoding: 'utf8' })
  const upstream = run('--upstream')
  assert.equal(upstream.status, 1, upstream.stderr)
  assert.match(upstream.stderr, /example\.rs\terror_handling\t/)
  const project = run()
  assert.equal(project.status, 0, project.stderr)
  // 后一次运行不能覆盖前一次证据，两个 JSON 都必须收录同一个源文件。
  for (const [result, mode] of [[upstream, 'upstream'], [project, 'project']]) {
    const [, path] = result.stdout.match(/^报告：(.+)$/m)
    assert.ok(path.endsWith(`/${mode}.json`))
    const { files } = JSON.parse(readFileSync(join(cwd, path), 'utf8'))
    assert.deepEqual(files.map(file => file.path), ['example.rs'])
    const metric = files[0].metrics.find(item => item.name === 'error_handling')
    assert.equal(metric.normalizedScore >= 95, mode === 'project')
  }
  // 未处理的内层调用必须在两套规则中都能阻断验收。
  writeFileSync(source, mixed)
  writeFileSync(join(cwd, 'nested.ts'), nestedUnawaited)
  for (const result of [run(), run('--upstream')]) {
    assert.equal(result.status, 1, result.stderr)
    assert.match(result.stderr, /example\.rs\terror_handling\t/)
    assert.match(result.stderr, /nested\.ts\terror_handling\t/)
  }
  assert.equal(run('--upstream', 'example.rs').status, 2)
})
