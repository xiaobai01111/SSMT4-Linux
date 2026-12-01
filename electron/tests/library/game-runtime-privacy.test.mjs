import assert from 'node:assert/strict'
import test from 'node:test'
import { launchSnapshot, programName } from '../../library/game-runtime/capture/launch-snapshot.mjs'
import { nativeEvent } from '../../library/game-runtime/capture/native-events.mjs'

// 直接构造执行器计划，不借用生成日志的字段作为子进程的真值。
function planFor(command, env) {
  return { command, config: { launch: { env } } }
}

function snapshot(plan, env) {
  const messages = [...launchSnapshot(plan, env, [])].map(event => event.message)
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
  const command = ['/test/program', '--option=' + '界'.repeat(150), '--', '--looksLikeFlag', 'line\nwith\u2028break', ...Array(130).fill('')]
  const messages = snapshot(planFor(command, rows), env)
  // 超限项不保留前缀；未超限项仍按单行格式显示。
  assert.match(messages[0], /^argv\[0\.\.7\] \(total=135\): "\/test\/program" \[TRUNCATED\] "--" "--looksLikeFlag" "line\\nwith\\u2028break"/)
  assert.equal(messages[15], 'argv[120..127] (total=135): "" "" "" "" "" "" "" "" [OMITTED 7]')
  assert.equal(messages[16], 'env[0..3] (total=130): ENV_0=[MISSING] ENV_1="" ENV_2="/actual/config path" ENV_3=""')
  assert.equal(messages.at(-1), 'env[124..127] (total=130): ENV_124="" ENV_125="" ENV_126="" ENV_127="" [OMITTED 2]')
})

test('启动详情保留合成凭据，即使其副本超出参数显示范围', () => {
  // 处于参数页数上限外的值不能导致其他字段中出现的原文被隐藏。
  const command = ['/test/program', 'https://name:embeddedPrivate@service.invalid/a',
    'copy of after\u200bPageLimit', 'copy of envFixtureSecret', ...Array(122).fill('ordinary'), '--', '--token', 'afterPageLimit']
  const env = { HEADER_SPEC: 'Authorization: Bearer fixture-only-secret', API_TOKEN_PRIVATE: 'envFixtureSecret', NOTE: 'alternate: afterPageLimit' }
  const plan = planFor(command, Object.entries(env).map(([key, value]) => ({ key, value })))
  const messages = snapshot(plan, env)
  assert.ok(messages[0].includes('"/test/program" "https://name:embeddedPrivate@service.invalid/a" "copy of after\\u200bPageLimit" "copy of envFixtureSecret"'))
  assert.ok(messages[15].endsWith('"--" "--token" [OMITTED 1]'))
  assert.equal(messages.at(-1),
    'env[0..2] (total=3): HEADER_SPEC="Authorization: Bearer fixture-only-secret" API_TOKEN_PRIVATE="envFixtureSecret" NOTE="alternate: afterPageLimit"')
})

test('生命周期摘要不遮蔽文件名，仍限长并转义控制字符', () => {
  assert.equal(programName('/game/token=fixture.exe'), 'token=fixture.exe')
  assert.equal(programName('/game/line\nprogram\u2028.exe'), 'line\\u000aprogram\\u2028.exe')
  assert.equal(programName('/game/' + '界'.repeat(54)), '[TRUNCATED]')
})

test('原生诊断保留路径、命令、环境与合成凭据的回显', () => {
  // 同时验证显示正文和私有帧的原始值，避免两条传递路径丢失文字。
  for (const line of [
    'Proton: Environment: HIDDEN_SETTING=launch-value', 'Proton: Command: fixtures.exe --key=argument-value',
    'Proton: Cookie: game_session=cookie-value', 'Proton: Password direct-value', 'DXVK: parsed --access-key flag-value',
    'DXVK: auth at https%3a%2f%2fuser:pass@local.test', 'DXVK: wrote 7', 'DXVK: wrote opaque-db-value',
    'DXVK: wrote opaque-api-value', 'DXVK: wrote opaque-wrapper-value', 'DXVK: wrote opaque-argument-value',
    'Authorization: Bearer fixture-only-secret', 'https://service.test/game%3fX-Amz-Signature%3dfixture',
    String.raw`Loaded Z:\game\signature_cache.dll`,
  ]) {
    const { message, rawMessage } = nativeEvent(line, 'application.stderr')
    assert.deepEqual([message, rawMessage], [line, line])
  }
})
