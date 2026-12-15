import assert from 'node:assert/strict'
import { mkdir, symlink, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { test } from 'node:test'
import { resolveProton } from '../fixtures/options.mjs'
import { fixtureWorkspace } from './game-runtime-files.mjs'

async function library(t) {
  const root = await fixtureWorkspace(t, 'ssmt4-proton-catalog-')
  let rows = []
  const install = async (name, fields = {}) => {
    const path = join(root, name)
    await mkdir(path, { recursive: true })
    // 文件内容不可执行，用权限和必需清单模拟被发现的工具。
    await writeFile(join(path, 'proton'), 'not executed', { mode: 0o700 })
    await writeFile(join(path, 'toolmanifest.vdf'), '')
    return { id: name, path, version: 'GE-Proton-11', managed: true, familyId: 'ge-proton', ...fields }
  }
  // 给 Rust 选择器提供已登记快照，不读取工作站的真实组件库。
  const save = (...versions) => { rows = versions }
  const choose = (version, directory) => resolveProton(root, { version, directory }, rows)
  return { root, install, save, choose }
}

test('Proton 旧偏好按已登记家族识别，不从版本显示名选择', async t => {
  const { install, save, choose } = await library(t)
  const first = await install('ge-proton.1.2', { version: 'Renamed', family: 'Alternate' })
  const other = await install('fork.1.2', { familyId: 'fork', version: first.version })
  // 两个家族都用了改过的版本名称，只有一条收据属于 GE。
  await save(first, other)
  assert.equal(await choose('ge'), first.path)
  assert.equal(await choose('local:fork.1.2'), other.path)
  // 固定安装丢失时不得回退到另一个同名版本，来源不明的同名安装也不能继承 GE 偏好。
  const mystery = await install('mystery', { familyId: null })
  await save({ ...first, missing: true }, mystery, other)
  await assert.rejects(choose('local:ge-proton.1.2'), /重新选择/)
  await assert.rejects(choose('ge'), /重新选择/)
  const second = await install('ge-proton.1.3', { version: first.version })
  await save(first, second)
  await assert.rejects(choose('ge'), /重新选择/)
  // 两个安装均有效时用户仍可精确固定所需版本。
  assert.equal(await choose('local:ge-proton.1.3'), second.path)
})

test('Steam Experimental 旧偏好不能由第三方同名目录授予，也不能跨库猜测', async t => {
  const { install, save, choose } = await library(t)
  const fields = { managed: false, source: 'Steam', version: 'Proton - Experimental', familyId: null }
  const third = await install('compatibilitytools.d/Proton - Experimental', fields)
  const first = await install('one/steamapps/common/Proton - Experimental', fields)
  const second = await install('two/steamapps/common/Proton - Experimental', fields)
  // 相同的目录名或 Steam 来源标记，各自都不足以锁定具体安装。
  await save(third, { ...first, source: 'Other' })
  await assert.rejects(choose('experimental'), /重新选择/)
  // 相同的目录名或 Steam 来源标记，各自都不足以锁定具体安装。
  await save(third, first)
  assert.equal(await choose('experimental'), first.path)
  // 两块磁盘各有一份相同的实验版，旧设置没有指定哪一个。
  await save(first, second)
  await assert.rejects(choose('experimental'), /重新选择/)
})

test('外部 Proton 固定真实路径，手动目录与明确自动选择独立生效', async t => {
  const { root, install, save, choose } = await library(t)
  const item = await install('external', { managed: false, imported: true })
  const alias = join(root, 'changed')
  // 模拟登记后外接目录被换成别名。
  await symlink(item.path, alias)
  await save(item, { ...item, path: alias }, { ...item, version: 'zzz', path: join(root, 'gone') })
  assert.equal(await choose('path:' + item.path), item.path)
  await assert.rejects(choose('path:' + alias), /重新选择/)
  assert.equal(await choose('default'), item.path)
  // 主动选择自定义路径时允许规范化，且无需查找本机登记。
  await save()
  assert.equal(await choose('custom', alias), item.path)
  await assert.rejects(choose('path:' + item.path), /重新选择/)
})
