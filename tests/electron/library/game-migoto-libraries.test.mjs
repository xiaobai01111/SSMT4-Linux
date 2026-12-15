import assert from 'node:assert/strict'
import { mkdir, readFile, readlink, rm, symlink } from 'node:fs/promises'
import { join, relative } from 'node:path'
import test from 'node:test'
import { checkDx11Files, folder, hiddenModFolders, migotoPaths, prepareMigotoFiles } from '../fixtures/migoto-layout.mjs'
import { runtimeQuery } from '../fixtures/native.mjs'
import { hash } from './game-wwmi-dx12-fixture.mjs'
import { assertMissing, fixtureFile, fixtureIo, fixtureWorkspace } from './game-runtime-files.mjs'

// 每次在独立数据根模拟部署，后端只能读取这一任务的回执。
const receiptAt = paths => join(paths.task, 'deployment.json')
const artifact = (path, content = 'fixture') => fixtureFile(path, content, 0o666)

async function workspace(t) {
  const root = await fixtureWorkspace(t, 'ssmt4-migoto-libraries-')
  // 工作区布局由 Rust 计算，预检不创建任何游戏目录。
  const paths = migotoPaths(root, '42')
  return { paths }
}

test('DX11 预检与启动均拒绝旧目录或缺失的部署链接，不写入用户目录', async t => {
  const { paths } = await workspace(t)
  await artifact(paths.bridge)
  await fixtureIo(mkdir, paths.importer)
  const mods = join(paths.importer, 'Mods'), shaders = join(paths.importer, 'ShaderFixes')
  const check = () => checkDx11Files(paths, { importer: 'efmi' }, 'libraries')
  const start = () => prepareMigotoFiles(paths, 'efmi')
  // 缺失和旧目标都必须失败，并保留链接的原始文本。
  for (const [link, old, expected] of [[mods, 'Mod', paths.mods], [shaders, 'ShaderFixes', paths.shaders]]) {
    const oldTarget = relative(paths.importer, join(paths.game, old))
    for (const verify of [check, start]) await assert.rejects(verify(), /未指向当前 DX11 工作区/)
    await assertMissing(link)
    await fixtureIo(symlink, oldTarget, link)
    for (const verify of [check, start]) await assert.rejects(verify(), /未指向当前 DX11 工作区/)
    assert.equal(await fixtureIo(readlink, link), oldTarget)
    await fixtureIo(rm, link)
    await fixtureIo(symlink, relative(paths.importer, expected), link)
  }
  // 校验不应沿路径创建用户内容。
  await assertMissing(paths.mods)
  await assertMissing(paths.shaders)
})

test('旧回执绑定了其他导入器时，私有资源保持不变', async t => {
  const { paths } = await workspace(t)
  const record = JSON.stringify({ version: 1, importerId: 'SRMI', installed: [], bridgeOutputs: [] })
  await artifact(receiptAt(paths), record)
  await artifact(paths.bridge)
  // 未提供底包时仍应先报归属不匹配，而不是走重新部署。
  await assert.rejects(prepareMigotoFiles(paths, 'efmi'), /导入器与游戏不匹配.*重新部署/)
  assert.equal(await fixtureIo(readFile, receiptAt(paths), 'utf8'), record)
  await assertMissing(join(paths.importer, 'd3d11.dll'), readFile)
})

test('旧回执损坏或缺少当前部署时，检查和启动都只读', async t => {
  const { paths } = await workspace(t)
  await assert.rejects(prepareMigotoFiles(paths), /先.*部署/)
  await artifact(paths.bridge)
  // 已有记录的类型错误不能降级为无回执兼容模式。
  const record = JSON.stringify({ version: 1, installed: [], bridgeOutputs: 'invalid' })
  await artifact(receiptAt(paths), record)
  await assert.rejects(checkDx11Files(paths, {}, 'libraries'), /部署记录无效.*重新部署/)
  await assert.rejects(prepareMigotoFiles(paths), /部署记录无效.*重新部署/)
  assert.equal(await fixtureIo(readFile, receiptAt(paths), 'utf8'), record)
  // 损坏记录不能触发自动部署或复制导入器。
  await assertMissing(paths.importer)
})

test('工作区查询拒绝非法任务号，区分禁用包目录和普通同名文件', async t => {
  const { paths } = await workspace(t)
  for (const task of ['../2', '01', '0', '12345678901234567890', 4]) {
    assert.throws(() => migotoPaths(paths.root, task), /有效的安装任务编号/)
  }
  await folder(paths.disabledMods, true)
  await folder(join(paths.mods, 'Sample.DISABLE'), true)
  await artifact(join(paths.mods, 'note.disable'))
  // 保留文件系统实际大小写。链接即使指向合法禁用仓也不能用来建立遮蔽挂载。
  assert.deepEqual((await hiddenModFolders(paths.mods)).sort(), ['.Mods', 'Sample.DISABLE'])
  const link = join(paths.mods, 'link.disable')
  await fixtureIo(symlink, paths.disabledMods, link)
  await assert.rejects(hiddenModFolders(paths.mods), /禁用 Mod 目录必须/)
  await assert.rejects(folder(link), /真实目录/)
  await assert.rejects(folder(join(paths.mods, 'note.disable'), true), /无法准备/)
})

test('只读查询不能发布文件，重新核对时不接受同长度内容替换', async t => {
  const root = await fixtureWorkspace(t, 'ssmt4-runtime-transfer-')
  const source = await artifact(join(root, 'chosen.dll'), 'release')
  const view = join(root, 'view')
  // 给出一个不存在的目标，核验查询只返回已验证文件的投影。
  const input = { kind: 'projectbunny', source, sha256: hash('release'), destination: view }
  const members = runtimeQuery('migoto-files', input)
  await assertMissing(view)
  assert.equal(members.length, 1)
  assert.equal(members[0].target, 'd3d12.dll')
  await artifact(source, 'altered')
  // 传输期间的再次核验和目标独占由 Rust 暂存器的单元测试覆盖。
  assert.throws(() => runtimeQuery('migoto-files', input), /SHA-256/)
  await assertMissing(view)
})
