import assert from 'node:assert/strict'
import { chmod, readFile, rename, symlink } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { planGame, runPayload } from '../fixtures/runtime.mjs'
import { readLaunchRequest } from '../fixtures/request.mjs'
import { assertMissing, fixtureFile, fixtureIo, fixtureWorkspace } from './game-runtime-files.mjs'

async function nativeProgram(t, entry) {
  const root = await fixtureWorkspace(t, 'ssmt4-import-native-')
  const target = { imported: true, gameDir: join(root, 'mapping'), importRoot: join(root, '外部游戏'), entry }
  // 程序只向测试目录写入真实工作路径和参数，无需图形服务、Wine 或网络。
  const marker = join(root, 'ran')
  const script = '#!/bin/sh\nprintf "%s\\n" "$0" "$PWD" "$1" > "$RECORD"\n'
  const executable = await fixtureFile(join(target.importRoot, entry), script, 0o700)
  // 映射本身是合法链接，映射下的相对路径仍须指向登记的游戏根内。
  await fixtureIo(symlink, target.importRoot, target.gameDir)
  const launch = { args: '"one argument"', env: [{ key: 'RECORD', value: marker }] }
  const config = readLaunchRequest({ launch, runtime: { mode: 'native' } })
  const plan = await planGame(root, { config, target })
  return { root, target, executable, marker, plan }
}

test('原生入口可无后缀或有扩展名，执行实际载荷并沿用登记入口的目录和参数', async t => {
  for (const entry of ['bin/Game', 'Linux Bin/Game.x86_64']) {
    const { target, executable, marker, plan } = await nativeProgram(t, entry)
    // 预览不能启动用户程序，实际执行使用同一份参数列表。
    await assertMissing(marker)
    assert.deepEqual(plan.command, [executable, 'one argument'])
    assert.equal(plan.proton, null)
    await runPayload(plan, { target }, {})
    assert.equal(await fixtureIo(readFile, marker, 'utf8'), [executable, dirname(executable), 'one argument', ''].join('\n'))
  }
})

test('计划生成后撤掉执行权限或把入口换成链接，执行阶段仍拒绝', async t => {
  // 两次都沿用成功规划的快照，以发现仅在预览时检查路径的回归。
  const { root, target, executable, marker, plan } = await nativeProgram(t, 'bin/Game')
  await fixtureIo(chmod, executable, 0o600)
  await assert.rejects(runPayload(plan, { target }, {}), /有效的主程序/)
  // 用另一个确实可以执行的目标来排除因权限不足而误判成功。
  await fixtureIo(chmod, executable, 0o700)
  const replacement = join(root, 'outside')
  await fixtureIo(rename, executable, replacement)
  await fixtureIo(symlink, replacement, executable)
  await assert.rejects(runPayload(plan, { target }, {}), /入口已变化/)
  await assertMissing(marker)
})
