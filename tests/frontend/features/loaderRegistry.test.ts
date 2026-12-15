import assert from 'node:assert/strict'
import test from 'node:test'
import { runtimeDeclarations } from '../../../src/shared/runtimeDeclarations.ts'

// 先模拟安装包中比静态页面更新的资源快照。仅该测试使用全局入口，结束后恢复。
test('宿主快照可以追加加载器并指定默认项，同一进程只请求一次', async (t) => {
  const original = Object.getOwnPropertyDescriptor(globalThis, 'ssmt4Desktop')
  t.after(() => {
    if (original) Object.defineProperty(globalThis, 'ssmt4Desktop', original)
    else Reflect.deleteProperty(globalThis, 'ssmt4Desktop')
  })
  const data = structuredClone(runtimeDeclarations)
  const id = 'sample-renderer'
  data.gameProfileDefaults.launch.migotoMode = id
  data.modulePaths.loaders = 'new/declarations/catalog.toml'
  Object.assign(data.loaders, { [id]: { ...data.loaders.dx12, label: 'Sample', manager: 'demo', graphicsApi: 'sample', required: ['example'] } })
  let reads = 0
  Object.assign(globalThis, { ssmt4Desktop: { runtimeDeclarations: () => { reads += 1; return data } } })
  // 独立模块实例不影响同批运行的设置和恢复测试。
  const path = new URL('../../../src/features/games/launch.ts?fixture=sample', import.meta.url)
  const api = await import(path.href)
  assert.equal(api.defaultMode, id)
  assert.equal(api.loaderFor(id).label, 'Sample')
  // 文件位置、图形接口和依赖来自宿主快照，不根据构建时的工作区名称推断。
  assert.equal(api.runtimePaths.loaders, 'new/declarations/catalog.toml')
  assert.equal(api.loaderFor(id).graphicsApi, 'sample')
  assert.deepEqual(api.loaderFor(id).required, ['example'])
  assert.equal(api.isMigotoMode('constructor'), false)
  assert.throws(() => api.loaderFor('missing'), /未登记/)
  // 编辑草稿不能改变本次安装提供的默认变量。
  const draft = api.launchDefaults()
  draft.env.push({ key: 'Sample', value: 'value' })
  assert.deepEqual(api.launchDefaults().env, [])
  assert.equal(reads, 1)
})
