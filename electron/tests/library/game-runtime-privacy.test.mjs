import assert from 'node:assert/strict'
import test from 'node:test'
import { launchSnapshot, programName } from '../../library/game-runtime/capture/launch-snapshot.mjs'
import { nativeEvent } from '../../library/game-runtime/capture/native-events.mjs'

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

test('启动详情先保护凭据及其副本，再分页和省略尾项', () => {
  const command = ['/test/program', 'https://name:embeddedPrivate@service.invalid/a',
    'copy of after\u200bPageLimit', 'copy of envFixtureSecret',
    'https%3a%2f%2fservice.invalid%2fa%3fX-Amz-Signature%3dsignedFixture',
    'alternate: embeddedPrivate', 'alternate: signedFixture', 'alternate: fixture-only-secret',
    '--token', '-looksLikeFlagCredential', '--password=inlineFixture', 'https://service.invalid/a?locale=en',
    ...Array(115).fill('ordinary'), '--token', 'afterPageLimit']
  // 尾部选项虽不展示，其值的副本仍可能出现在前几页或环境摘要中。
  const env = { HEADER_SPEC: 'Authorization: Bearer fixture-only-secret', API_TOKEN_PRIVATE: 'envFixtureSecret',
    NOTE: 'alternate: afterPageLimit', URL_NOTE: 'alternate: signedFixture', ORDINARY: 'normal value' }
  const plan = planFor(command, Object.entries(env).map(([key, value]) => ({ key, value })))
  const messages = snapshot(plan, env)
  assert.equal(messages[0], `argv[0..7] (total=129): "/test/program" ${Array(7).fill('[REDACTED]').join(' ')}`)
  assert.match(messages[1], /: \[REDACTED\] \[REDACTED\] \[REDACTED\] "https:\/\/service\.invalid\/a\?locale=en"/)
  assert.ok(messages[15].endsWith('[REDACTED] [OMITTED 1]'))
  assert.equal(messages[16], 'env[0..3] (total=5): HEADER_SPEC=[REDACTED] [REDACTED]=[REDACTED] NOTE=[REDACTED] URL_NOTE=[REDACTED]')
  assert.equal(messages.at(-1), 'env[4..4] (total=5): ORDINARY="normal value"')
  assert.doesNotMatch(messages.join('\n'), /embeddedPrivate|after(?:\\u200b)?PageLimit|envFixtureSecret|signedFixture|fixture-only-secret|looksLikeFlagCredential|inlineFixture/)
})

test('凭据分隔跨页仍保护值；只从选定环境学习副本', () => {
  const rows = Array.from({ length: 128 }, (_, i) => ({ key: 'ENV_' + i, value: '' }))
  rows.push({ key: 'DB_PASSWORD', value: 'selectedOnly' })
  const env = { DB_PASSWORD: 'selectedOnly', UNSELECTED_TOKEN: 'unselectedValue' }
  // 未选中的环境项既不显示，也不应把恰好同名的普通参数误当秘密。
  const command = ['/test/program', 'selectedOnly', 'unselectedValue', 'one', 'two', 'three', 'four',
    '--password', 'crossPageValue', '-windowed']
  const messages = snapshot(planFor(command, rows), env)
  assert.match(messages[0], /"\/test\/program" \[REDACTED\] "unselectedValue".* \[REDACTED\]$/)
  assert.equal(messages[1], 'argv[8..9] (total=10): [REDACTED] "-windowed"')
  assert.doesNotMatch(messages.join('\n'), /selectedOnly|crossPageValue|UNSELECTED_TOKEN/)
})

test('相邻的凭据选项有歧义时不泄露后一个值', () => {
  // 形似新开关的值仍可属于前一个凭据；后面的正文不能因此暴露。
  const messages = snapshot(planFor(['/game', '--token', '-nextCredential', 'unlabelledFixture', '-windowed'], []), {})
  assert.equal(messages[0], 'argv[0..4] (total=5): "/game" [REDACTED] [REDACTED] [REDACTED] "-windowed"')
})

test('生命周期摘要保护凭据文件名，仍限长并转义控制字符', () => {
  assert.equal(programName('/game/token=fixture.exe'), '[REDACTED]')
  assert.equal(programName('/game/token_cache.exe'), 'token_cache.exe')
  assert.equal(programName('/game/line\nprogram\u2028.exe'), 'line\\u000aprogram\\u2028.exe')
  assert.equal(programName('/game/' + '界'.repeat(54)), '[TRUNCATED]')
})

test('任意游戏、Proton 和 DXVK 正文不回显到普通诊断帧', () => {
  // 已知日志前缀只用于分类，不足以证明正文来自可信诊断字段。
  for (const line of [
    'Proton: Environment: HIDDEN_SETTING=launch-value', 'Proton: Command: fixtures.exe --key=argument-value',
    'Proton: Cookie: game_session=cookie-value', 'Proton: Password direct-value', 'DXVK: parsed --access-key flag-value',
    'DXVK: auth at https%3a%2f%2fuser:pass@local.test', 'DXVK: wrote 7', 'DXVK: wrote opaque-db-value',
    'DXVK: wrote opaque-api-value', 'DXVK: wrote opaque-wrapper-value', 'DXVK: wrote opaque-argument-value',
    'Authorization: Bearer fixture-only-secret', 'https://service.test/game%3fX-Amz-Signature%3dfixture',
    String.raw`Loaded Z:\game\signature_cache.dll`,
  ]) {
    const event = nativeEvent(line, 'application.stderr')
    assert.deepEqual([event.event, event.fields.stream, event.message, event.rawMessage], ['output', 'application.stderr', '[REDACTED]', undefined])
  }
})
