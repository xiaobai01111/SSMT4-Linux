import assert from 'node:assert/strict'
import { mkdir, readFile, readlink, rename, rm, symlink, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import test from 'node:test'
import { checkDx11Files, migotoPaths, prepareMigotoFiles, stageMigotoFiles } from '../../library/game-runtime/migoto-layout.mjs'
import { assertMissing, fixtureFile, fixtureIo, fixtureWorkspace, readFixtureJson } from './game-runtime-files.mjs'

// 验签必须使用正式发布的二进制，不能用测试生成的替代品。
const libraryDirectory = process.env.SSMT4_TEST_XXMI_DIR
const signedFixture = { skip: !libraryDirectory && '需要 SSMT4_TEST_XXMI_DIR 指向正式签名发布目录' }
const libraries = ['d3d11.dll', 'd3dcompiler_47.dll', '3dmloader.dll']
const bridgeLog = 'bridge/bridge-output.log'
const receiptAt = paths => join(paths.task, 'deployment.json')
const readReceipt = paths => readFixtureJson(receiptAt(paths))
const artifact = (path, content = 'fixture') => fixtureFile(path, content, 0o666)

async function workspace(t) {
  const root = await fixtureWorkspace(t, 'ssmt4-migoto-libraries-')
  const paths = migotoPaths(root, '42')
  const options = { libraryDirectory, packageDirectory: join(root, 'package'), executable: join(root, 'Bridge.exe') }
  // 游戏目录不提供任何部署资源；底包只准备部署所需的基本布局。
  await fixtureIo(mkdir, paths.game, { recursive: true })
  await artifact(options.executable)
  await artifact(join(options.packageDirectory, 'Core', 'base.ini'))
  await artifact(join(options.packageDirectory, 'd3dx.ini'), '[Loader]\n')
  const deploy = async metadata => {
    const stage = join(root, 'stage')
    await fixtureIo(mkdir, stage)
    const signatures = await stageMigotoFiles(paths, stage, options, metadata)
    await fixtureIo(mkdir, paths.root, { recursive: true })
    await fixtureIo(rename, stage, paths.task)
    return signatures
  }
  return { paths, deploy, options }
}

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

test('Linux 只向私有任务部署三个签名库；已部署副本可离线复用', signedFixture, async t => {
  const { paths, deploy, options } = await workspace(t)
  const gameFile = join(paths.game, 'd3d11.dll')
  const prefixFile = join(paths.game, 'Prefix', 'drive_c', 'windows', 'system32', 'd3dcompiler_47.dll')
  // 游戏和 Prefix 都放入同名 DLL，避免测试仅覆盖用户没有自带文件的情形。
  await artifact(gameFile, '用户游戏文件')
  await artifact(prefixFile, '用户前缀文件')
  // 底包混入的 DLL 不是签名源；用户 Mod 也不应进入可清理清单。
  await artifact(join(options.packageDirectory, 'D3D11.DLL'), '非 XXMI 库')
  await artifact(join(paths.mods, 'personal.ini'), '用户 Mod')
  // 对照独立发布清单及原始字节，不以刚生成的回执作为签名真值。
  const { signatures } = await readFixtureJson(join(libraryDirectory, 'Manifest.json'))
  const expected = Object.fromEntries(libraries.map(name => [name, signatures[name]]))
  assert.deepEqual(await deploy({ importerId: 'efmi' }), expected)
  const record = await readReceipt(paths)
  for (const name of libraries) {
    assert.deepEqual(await fixtureIo(readFile, join(paths.importer, name)), await fixtureIo(readFile, join(libraryDirectory, name)))
    assert.ok(record.installed.includes(`Importer/${name}`))
  }
  assert.deepEqual(record.bridgeOutputs, [])
  assert.equal(await fixtureIo(readFile, gameFile, 'utf8'), '用户游戏文件')
  assert.equal(await fixtureIo(readFile, prefixFile, 'utf8'), '用户前缀文件')
  assert.ok(!record.installed.includes('Importer/Mods/personal.ini'))
  // 移除底包和 Bridge 后，预检和启动都只能依赖已部署的资料。
  await fixtureIo(rm, options.packageDirectory, { recursive: true })
  await fixtureIo(rm, options.executable)
  assert.deepEqual(await checkDx11Files(paths, { options: {}, importer: 'efmi' }, 'libraries'), expected)
  assert.deepEqual(await prepareMigotoFiles(paths, 'efmi'), expected)
  await fixtureIo(writeFile, join(paths.libraries, '3dmloader.dll'), '篡改签名源库')
  await assert.rejects(prepareMigotoFiles(paths), /签名无效.*3dmloader\.dll/)
})

test('只读预检不补旧库；启动只补旧回执登记的副本并迁移清单', signedFixture, async t => {
  const { paths, deploy } = await workspace(t)
  const deployment = { importerId: 'srmi', packages: { importer: 'v2', library: 'v1' } }
  const signatures = await deploy(deployment)
  const current = await readReceipt(paths)
  // 旧版回执把后来纳入安装清单的 DLL 记作 Bridge 输出。
  const legacyOutputs = ['Importer/d3d11.dll', 'Importer/d3dcompiler_47.dll', 'Ini Optimizer/SRMI.json']
  const old = { ...current, installed: current.installed.filter(entry => !legacyOutputs.includes(entry)),
    bridgeOutputs: [...legacyOutputs, bridgeLog] }
  const receipt = JSON.stringify(old)
  const compiler = join(paths.importer, 'd3dcompiler_47.dll')
  const optimizer = join(paths.task, 'Ini Optimizer', 'SRMI.json')
  await fixtureIo(writeFile, receiptAt(paths), receipt)
  await fixtureIo(rm, compiler)
  // 未登记的 INI 和旧优化器缓存都不是待恢复的库，不得清理。
  await artifact(join(paths.importer, 'unregistered.ini'), '外部文件')
  await artifact(optimizer, '旧缓存')
  // 即使旧回执可以补库，也先检查请求的导入器，不写回或迁移回执。
  await assert.rejects(checkDx11Files(paths, { options: {}, importer: 'efmi' }, 'libraries'), /导入器与游戏不匹配.*重新部署/)
  await assert.rejects(checkDx11Files(paths, { options: {}, importer: 'srmi' }, 'libraries'), /缺少已签名副本.*d3dcompiler_47\.dll/)
  await assertMissing(compiler, readFile)
  assert.equal(await fixtureIo(readFile, receiptAt(paths), 'utf8'), receipt)
  assert.deepEqual(await prepareMigotoFiles(paths, 'srmi'), signatures)
  assert.deepEqual(await fixtureIo(readFile, compiler), await fixtureIo(readFile, join(libraryDirectory, 'd3dcompiler_47.dll')))
  assert.deepEqual(await readReceipt(paths), { ...current, bridgeOutputs: [bridgeLog] })
  assert.equal(await fixtureIo(readFile, optimizer, 'utf8'), '旧缓存')
  assert.equal(await fixtureIo(readFile, join(paths.importer, 'unregistered.ini'), 'utf8'), '外部文件')
})

test('旧任务缺少归属、私有副本签名不符或已有链接时不覆盖或补其他库', signedFixture, async t => {
  const { paths, deploy } = await workspace(t)
  const signatures = await deploy({ importerId: 'efmi' })
  const record = await readReceipt(paths)
  const direct3d = join(paths.importer, 'd3d11.dll'), compiler = join(paths.importer, 'd3dcompiler_47.dll')
  // 无回执时完整库仍可用；缺失后才需要证明待补文件的归属。
  await fixtureIo(rm, receiptAt(paths))
  assert.deepEqual(await prepareMigotoFiles(paths), signatures)
  await assertMissing(receiptAt(paths), readFile)
  await fixtureIo(rm, direct3d)
  await assert.rejects(prepareMigotoFiles(paths), /缺少能确认归属.*重新部署/)
  await assertMissing(direct3d, readFile)
  // 恢复回执也不授权覆盖私有目录中原先存在的不可信库。
  const receipt = JSON.stringify(record)
  await fixtureIo(writeFile, receiptAt(paths), receipt)
  await fixtureIo(writeFile, compiler, '未知副本')
  await assert.rejects(prepareMigotoFiles(paths, 'efmi'), /签名无效.*d3dcompiler_47\.dll.*重新部署/)
  assert.equal(await fixtureIo(readFile, compiler, 'utf8'), '未知副本')
  await assertMissing(direct3d, readFile)
  await fixtureIo(rm, compiler)
  const signedCompiler = join(paths.libraries, 'd3dcompiler_47.dll')
  // 即使目标是已验签的源库，链接也不是可复用的私有副本。
  await fixtureIo(symlink, signedCompiler, compiler)
  await assert.rejects(prepareMigotoFiles(paths), /缺少有效的 d3dcompiler_47\.dll.*重新部署/)
  assert.equal(await fixtureIo(readlink, compiler), signedCompiler)
  const alias = join(paths.importer, 'D3DCOMPILER_47.DLL')
  // Windows 下等价的大小写变体仍占着部署目标的名字。
  await fixtureIo(rename, compiler, alias)
  await assert.rejects(prepareMigotoFiles(paths), /路径冲突.*D3DCOMPILER_47\.DLL.*重新部署/)
  assert.equal(await fixtureIo(readlink, alias), signedCompiler)
  await assertMissing(direct3d, readFile)
})
