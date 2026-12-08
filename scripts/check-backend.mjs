import { spawnSync } from 'node:child_process'
import { mkdirSync, mkdtempSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = 'target/backend-checks'
const usage = '用法：node scripts/check-backend.mjs [required|extended|miri|bench|concurrency]'
// 后端和前端使用同一份原始分数门禁；分析失败时不能沿用旧报告。
const quality = 'sh scripts/checks/quality-tool.sh analyze . --format json > "$1" && jq -ers -f scripts/checks/quality-gate.jq "$1"'

const modes = {
  required: reports => [
    ['rustfmt', 'cargo', 'fmt', '--all', '--', '--check'],
    ['clippy', 'cargo', 'clippy', '--locked', '--all-targets', '--', '-D', 'warnings'],
    ['compile', 'cargo', 'check', '--locked', '--all-targets'],
    // Cargo 集成目标已驱动真实原生宿主与 IPC，不再重复运行同一目标。
    ['tests', 'cargo', 'test', '--locked', '--no-fail-fast'],
    ['release', 'cargo', 'build', '--locked', '--release', '--bin', 'ssmt4-linux'],
    ['quality', 'sh', '-c', quality, 'quality', join(reports, 'quality.json')],
  ],
  extended: reports => [
    ['coverage', 'cargo', 'llvm-cov', '--locked', '--lcov', '--output-path', join(reports, 'coverage.lcov')],
    ['advisories', 'cargo', 'audit'],
    ['dependencies', 'cargo', 'machete'],
    ['licenses', 'cargo', 'deny', '--locked', 'check', 'licenses'],
  ],
  // Miri 保持默认隔离：只跑不依赖文件、原生库或实时时钟的安装规则校验。
  miri: () => [['miri', 'cargo', '+nightly', 'miri', 'test', '--locked', '--lib', 'scoped_rules_validate_paths_even_in_another_channel']],
  bench: () => [['benchmark', 'cargo', 'test', '--locked', '--release', '--lib', 'benchmark_logging_pipeline', '--', '--ignored', '--nocapture']],
  concurrency: () => [['concurrency', 'cargo', 'test', '--locked', '--test', 'database_startup', '--test', 'logging', 'concurrent_']],
}

function run(reports, [stage, ...command]) {
  const log = join(reports, `${stage}.log`)
  console.log(`\n=== ${stage} ===`)
  // 完整保存 rustfmt 等报告；命令与日志路径均通过参数传递，不拼接为 shell 源码。
  const args = ['-c', 'log=$1; shift; exec "$@" > "$log" 2>&1', 'backend-check', log, ...command]
  const { status, error, signal } = spawnSync('sh', args, { stdio: 'inherit' })
  if (status === 0) {
    console.log(`通过：${log}`)
  } else {
    console.error(`未通过（${error?.message ?? signal ?? `退出码 ${status}`}）：${log}`)
    // 即使一个测试目标或外部工具失败，也运行其余独立阶段。
    process.exitCode = 1
  }
}

function main() {
  const [mode = 'required', ...extra] = process.argv.slice(2)
  if (!extra.length && (mode === '--help' || mode === '-h')) return console.log(usage)
  if (extra.length || !Object.hasOwn(modes, mode)) {
    console.error(usage)
    process.exitCode = 2
    return
  }
  // 无效参数不创建报告；有效运行独立建目录并以仓库根目录解析 Cargo 与策略文件。
  process.chdir(fileURLToPath(new URL('..', import.meta.url)))
  mkdirSync(root, { recursive: true })
  const reports = mkdtempSync(join(root, 'run-'))
  for (const command of modes[mode](reports)) run(reports, command)
  console.log(`\n报告：${reports}`)
}

main()
