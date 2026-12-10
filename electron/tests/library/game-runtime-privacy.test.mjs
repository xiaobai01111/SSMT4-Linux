import assert from 'node:assert/strict'
import test from 'node:test'
import { launchSnapshot, programName } from '../../library/game-runtime/capture/launch-snapshot.mjs'

// 直接构造执行器计划，不借用生成日志的字段作为子进程的真值。
function planFor(command, env) {
  return { command, config: { launch: { env } } }
}

function snapshot(plan, env) {
  const messages = [...launchSnapshot(plan, env, []).events()].map(event => event.message)
  // 每一页都是独立的单行消息；不同页不能意外合并成 *X。
  assert.equal(new Set(messages).size, messages.length)
  for (const message of messages) {
    assert.doesNotMatch(message, /[\r\n\u2028\u2029]/u)
    assert.ok(Buffer.byteLength(message) <= 4096)
  }
  return messages
}

test('启动详情区分超限、空值、缺失与实际生效值', () => {
  // 以多字节字符触及字节预算；分隔符后的普通位置参数按原字面显示。
  const rows = Array.from({ length: 130 }, (_, i) => ({ key: 'ENV_' + i, value: '' }))
  const env = Object.fromEntries(rows.slice(1).map(({ key, value }) => [key, value]))
  env.ENV_2 = '/actual/config path'
  // 数组里的环境项声明顺序保留；缺失值必须与有意传入的空字符串区别显示。
  const command = ['/test/program', '--option=' + '界'.repeat(150), '--', '--looksLikeFlag', 'line\nwith\u2028break', ...Array(130).fill('')]
  const messages = snapshot(planFor(command, rows), env)
  // 超限项不保留前缀；未超限项仍按单行格式显示。
  assert.match(messages[0], /^argv\[0\.\.7\] \(total=135\): "\/test\/program" \[TRUNCATED\] "--" "--looksLikeFlag" "line\\nwith\\u2028break"/)
  assert.equal(messages[15], 'argv[120..127] (total=135): "" "" "" "" "" "" "" "" [OMITTED 7]')
  assert.equal(messages[16], 'env[0..3] (total=130): ENV_0=[MISSING] ENV_1="" ENV_2="/actual/config path" ENV_3=""')
  assert.equal(messages.at(-1), 'env[124..127] (total=130): ENV_124="" ENV_125="" ENV_126="" ENV_127="" [OMITTED 2]')
})

test('启动快照跨页完整显示真实参数和选定环境，不列出无关继承项', () => {
  const env = { GAME_API_TOKEN: 'actual-session', NOTE: 'windowed mode', HOST_ONLY_TOKEN: 'not selected' }
  const command = ['/test/program', '--profile', 'dx12', '/game/cache', 'https://game.invalid/', '', '-windowed',
    '--token', 'actual-session', '-no-overlay']
  const plan = planFor(command, [{ key: 'GAME_API_TOKEN', value: 'old-config-value' }, { key: 'NOTE', value: '' }])
  const messages = snapshot(plan, env)
  assert.deepEqual(messages, [
    'argv[0..7] (total=10): "/test/program" "--profile" "dx12" "/game/cache" "https://game.invalid/" "" "-windowed" "--token"',
    'argv[8..9] (total=10): "actual-session" "-no-overlay"',
    'env[0..1] (total=2): GAME_API_TOKEN="actual-session" NOTE="windowed mode"',
  ])
})

test('生命周期摘要显示文件名，仍限长并转义控制字符', () => {
  assert.equal(programName('/game/token=fixture.exe'), 'token=fixture.exe')
  assert.equal(programName('/game/token_cache.exe'), 'token_cache.exe')
  assert.equal(programName('/game/line\nprogram\u2028.exe'), 'line\\u000aprogram\\u2028.exe')
  assert.equal(programName('/game/' + '界'.repeat(54)), '[TRUNCATED]')
})
