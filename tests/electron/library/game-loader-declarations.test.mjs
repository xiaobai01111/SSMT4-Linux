import assert from 'node:assert/strict'
import { cp, mkdir, readFile, readlink, symlink, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { parse, stringify } from 'smol-toml'
import { runtimeQuery } from '../fixtures/native.mjs'
import { stageSession } from './game-migoto-dx12-worker.mjs'
import { assertMissing, dx12Workspace as workspace, fixtureIo } from './game-runtime-files.mjs'

async function readDeclaration(path) {
  const contents = await fixtureIo(readFile, path, 'utf8')
  try {
    return parse(contents)
  } catch (cause) {
    throw new Error(`无法解析测试资源声明：${path}`, { cause })
  }
}

async function writeDeclaration(path, declaration) {
  let contents
  try {
    contents = stringify(declaration)
  } catch (cause) {
    throw new Error(`无法编码测试资源声明：${path}`, { cause })
  }
  // 保留 I/O 的源路径和目标路径，区分夹具错误与宿主的校验错误。
  return fixtureIo(writeFile, path, contents)
}

test('资源改名贯通新加载器的预检、环境和只读会话暂存', async t => {
  const data = await workspace(t)
  const resources = join(data.root, 'resource')
  const runtime = join(resources, 'Runtime')
  // 所有变体都写入测试自己的副本，随包信任策略仍从原目录读取。
  await fixtureIo(cp, fileURLToPath(new URL('../../../resource/Runtime/', import.meta.url)), runtime, { recursive: true })
  const environment = { SSMT4_WORKTREE_RESOURCES: resources, SSMT4_DESKTOP_PORT: '3000' }
  const loadersPath = join(runtime, 'mods/loaders/registry.toml')
  const loaders = await readDeclaration(loadersPath)
  // 同一个受支持协议可以登记新 ID，发布目录、配置和资源槽位来自该 ID 的完整声明。
  const id = 'test-mount'
  const loader = structuredClone(loaders.dx12)
  loaders[id] = loader
  loader.sequence = 410
  loader.config = 'session-new.ini'
  loader.slots = ['d3d12.dll', 'session-new.ini', 'packs', 'shaders']
  Object.assign(loader.mount.proxy, { mods: 'packs', shaders: 'shaders' })
  const environmentPath = join(runtime, 'games/runtime/environment.toml')
  const variables = await readDeclaration(environmentPath)
  // 在预览中同时核对自定义键和值，以及旧键在改名后的缺失。
  variables.bridge.overrides = 'FIXTURE_DLL_RULES'
  await writeDeclaration(environmentPath, variables)
  data.profile.launch.migotoMode = id
  data.profile.runtime.proton.dllOverrides = 'sample=n'
  const prepare = () => runtimeQuery('prepare', {
    profile: data.profile,
    target: data.target,
    migoto: { ...data.snapshot, gameId: 'example-title' },
    inherited: {},
  }, environment)

  // 分别触发图形协议不匹配和当前渲染器缺少必需组件。
  for (const config of [
    { graphicsApi: 'dx11', required: ['dxvk'] },
    { graphicsApi: 'dx12', required: ['dxvk'] },
  ]) {
    await writeDeclaration(loadersPath, { ...loaders, [id]: { ...loader, ...config } })
    assert.throws(prepare, /加载器资源 test-mount 的 (?:graphicsApi|required)/)
  }

  // 同时修改两份加载器记录也不能改变 v4 支持的形状或删掉渲染器要求的组件。
  const policyPath = join(runtime, 'mods/loaders/policy.toml')
  const policy = await readDeclaration(policyPath)
  const bridge = policy.bridge.proxy
  const wrongWire = { ...bridge, graphicsApi: 'dx11', wireBackend: 'dx11' }
  const fewerComponents = { ...bridge, required: ['dxvk'] }
  // 活动资源中的同名信任表不参与解释随包二进制的 ABI。
  const trustPath = join(runtime, 'distribution/trust.toml')
  const trust = await readDeclaration(trustPath)
  trust.bridge_abi.backends.dx11 = 'mounted'
  await writeDeclaration(trustPath, trust)
  const mismatch = /加载器资源 test-mount 的 (?:wireBackend|required)/
  for (const proxy of [wrongWire, fewerComponents]) {
    await writeDeclaration(policyPath, { ...policy, bridge: { ...policy.bridge, proxy } })
    const { graphicsApi, required } = proxy
    await writeDeclaration(loadersPath, { ...loaders, [id]: { ...loader, graphicsApi, required } })
    assert.throws(prepare, mismatch)
  }
  // 恢复合法策略和登记项，让后续断言只验证资源改名后的行为。
  await writeDeclaration(policyPath, policy)
  await writeDeclaration(loadersPath, loaders)
  // 可更新的资源不能让部署、工作区预览或撤销使用镜像指定的缓存根。
  const artifactsPath = join(runtime, 'mods/packages/artifacts.toml')
  const artifacts = await readDeclaration(artifactsPath)
  await writeDeclaration(artifactsPath, { ...artifacts, storage: { ...artifacts.storage, root: 'mirror-cache' } })
  assert.throws(prepare, /存储布局与随包声明不一致/)
  await assertMissing(join(data.root, 'mirror-cache'))
  await writeDeclaration(artifactsPath, artifacts)
  const oldName = join(dirname(data.app), 'd3dx.ini')
  await fixtureIo(writeFile, oldName, 'user-file')
  // 兼容层档案名称独立于 v4 桥接器解析的会话格式。
  const modesPath = join(runtime, 'games/runtime/environments.toml')
  const environments = await readDeclaration(modesPath)
  environments.modes['test-windows-runtime'] = { ...environments.modes.proton, label: 'Test Windows runtime' }
  await writeDeclaration(modesPath, environments)
  // 自定义环境名沿用原声明的协议和组件绑定，宿主仍须回报所选环境名。
  data.profile.runtime.mode = 'test-windows-runtime'
  const plan = prepare()
  assert.equal(plan.bridge.config.loader.id, id)
  assert.equal(plan.bridge.config.environment.runtime, 'test-windows-runtime')
  assert.equal(plan.gameEnv.FIXTURE_DLL_RULES, 'sample=n;d3d12,d3d12core,dxgi=n')
  assert.equal(plan.gameEnv.WINEDLLOVERRIDES, undefined)

  // 暂存仍从已有的任务工作区读取，挂载后的相对路径由新加载器声明给出。
  const taskDir = join(data.root, 'Game/42/Mod/DX12')
  for (const folder of ['Mods', 'ShaderFixes']) await fixtureIo(mkdir, join(taskDir, folder), { recursive: true })
  const stage = await stageSession(t, plan, environment)
  const config = await fixtureIo(readFile, join(stage.runtime, 'session-new.ini'), 'utf8')
  assert.match(config, /include_recursive = packs/)
  await assertMissing(join(stage.runtime, 'd3dx.ini'))
  assert.equal(await fixtureIo(readFile, oldName, 'utf8'), 'user-file')

  // 游戏目录里大小写不同的悬空链接也会阻止暂存，原链接仍由用户持有。
  const collision = join(dirname(data.app), 'SESSION-NEW.INI')
  await fixtureIo(symlink, 'missing', collision)
  assert.throws(prepare, /SESSION-NEW.INI/)
  assert.equal(await fixtureIo(readlink, collision), 'missing')
})
