import { spawnSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

// 每次使用新目录；子进程启动失败也不会把上一次的报告当作本次结果。
const root = 'target/frontend-checks'
mkdirSync(root, { recursive: true })
const reports = mkdtempSync(join(root, 'run-'))
const stages = {}
const node = process.execPath
// pnpm 提供真实的启动器路径；PATH 上的转发脚本可能只能由 shell 运行。
const pnpm = process.env.npm_execpath ?? 'pnpm'

// 继承终端输出，方便定位类型、测试和审计失败的第一条诊断。
function check(name, command, args, options = {}) {
  console.log(`\n=== ${name} ===`)
  const { status, error, signal } = spawnSync(command, args, { stdio: 'inherit', ...options })
  if (error || signal) console.error(error ?? `被信号 ${signal} 终止`)
  return (stages[name] = status === 0)
}

function quality() {
  const filename = join(reports, 'quality.json')
  // 前后端共用锁定的分析器；安装输出留在 stderr，不能混入原始报告。
  const args = ['-c', 'exec sh tests/quality/quality-tool.sh analyze . --format json > "$1"', 'quality', filename]
  if (!check('代码质量分析', 'sh', args)) return
  check('代码质量门禁', 'jq', ['-ers', '-f', 'tests/quality/quality-gate.jq', filename])
}

// Node 覆盖率包含从未加载的源码；不将测试夹具和声明文件混入分母。
function unitTests() {
  check('单元与 IPC 测试', node, [
    '--test', '--experimental-test-coverage', '--test-coverage-include-all',
    '--test-coverage-include=src/**/*.ts', '--test-coverage-include=electron/**/*.{js,mjs,cjs}',
    '--test-coverage-exclude=**/*.d.ts', '--test-coverage-lines=80',
    '--test-reporter=spec', '--test-reporter-destination=stdout',
    '--test-reporter=./tests/quality/node-test-results.mjs', `--test-reporter-destination=${join(reports, 'unit.json')}`,
    // 前端逻辑与 IPC 共用 Node 覆盖率，组件用例由下方的 Vitest 单独收集。
    'tests/frontend/{features,shared,stores}/**/*.test.ts',
    'tests/electron/**/*.test.{mjs,ts}',
  ])
}

// Vitest 的 JSON 用于计数；覆盖率的文件范围与 Node 套件分开。
function componentTests() {
  check('Vue 组件测试', pnpm, [
    'exec', 'vitest', 'run', '--reporter=default', '--reporter=json',
    `--outputFile.json=${join(reports, 'components.json')}`, '--coverage.enabled',
    `--coverage.reportsDirectory=${join(reports, 'components-coverage')}`,
  ])
}

function integrationTests() {
  // 探针固定读取 .output/public 和 target/debug，使用相同的构建路径。
  if (!check('Nuxt 静态构建', pnpm, ['generate'])) return null
  if (!stages['桌面测试宿主构建']) return null
  const startup = check('桌面启动不超过 3 秒', node, ['tests/desktop/recovery/test-metadata-recovery.mjs', '--startup'])
  const logs = check('桌面集成与渲染性能', node, ['tests/desktop/logging/test-live-logs.mjs'], {
    env: { ...process.env, SSMT4_TEST_LOG_SETTINGS_ONLY: '0' },
  })
  const recovery = check('托管游戏补件与安装登记恢复', node, ['tests/desktop/recovery/test-metadata-recovery.mjs', '--exception-actions'])
  const browser = check('普通窗口核对历史浏览器来源', node, ['tests/desktop/recovery/test-metadata-recovery.mjs', '--browser-source-check'])
  const results = [startup, logs, recovery, browser]
  const passed = results.filter(Boolean).length
  return { passed, failed: results.length - passed, skipped: 0 }
}

function testReport(file) {
  try {
    return JSON.parse(readFileSync(join(reports, file), 'utf8'))
  } catch (cause) {
    // 没有结果时不能把测试数记作零并按通过处理。
    console.error(`未生成有效测试报告 ${file}：`, cause.message)
    return null
  }
}

function saveSummary(summary) {
  const filename = join(reports, 'summary.json')
  try {
    return writeFileSync(filename, JSON.stringify(summary, null, 2) + '\n')
  } catch (cause) {
    throw new Error(`无法写入前端检查报告：${filename}`, { cause })
  }
}

// 跳过项不进分母；缺少整套报告时标记不完整，不展示为全量通过。
function summarize(integration) {
  const unit = testReport('unit.json')
  const components = testReport('components.json')
  const tests = {
    unit: unit && { passed: unit.passed, failed: unit.failed + unit.cancelled, skipped: unit.skipped + unit.todo },
    components: components && { passed: components.numPassedTests, failed: components.numFailedTests, skipped: components.numPendingTests + components.numTodoTests },
    integration,
  }
  const results = Object.values(tests).filter(Boolean)
  const passed = results.reduce((sum, suite) => sum + suite.passed, 0)
  const failed = results.reduce((sum, suite) => sum + suite.failed, 0)
  const passRate = passed + failed ? 100 * passed / (passed + failed) : null
  const complete = results.length === Object.keys(tests).length
  saveSummary({ stages, tests, complete, passRate })
  console.log(`\n已执行测试：${passed} 通过 / ${failed} 未通过；通过率 ${passRate?.toFixed(2) ?? '—'}${passRate === null ? '' : '%'}${complete ? '' : '（未完整执行）'}`)
  console.log(`报告：${reports}`)
  if (!complete || Object.values(stages).includes(false)) process.exitCode = 1
}

// 独立阶段继续执行，避免一个安全或静态检查失败遮住其余结果。
check('格式与代码规范', pnpm, ['lint:frontend'])
check('TypeScript 类型检查', pnpm, ['type-check'])
check('桌面测试宿主构建', 'cargo', ['build', '--locked', '--bin', 'ssmt4-linux', '--target-dir', 'target'])
unitTests()
componentTests()
check('依赖安全', pnpm, ['audit', '--audit-level=low', '--registry=https://registry.npmjs.org/'])
quality()
summarize(integrationTests())
