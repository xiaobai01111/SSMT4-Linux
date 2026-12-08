import assert from 'node:assert/strict'
import test from 'node:test'
import { canInstallRelease, canRemoveLocal, groupProtonVersions, localOptions } from '../../../src/features/runtime/proton.ts'
import { translate } from '../../../locales/translate.mjs'
import { bindVersions } from '../../library/proton.mjs'
import { attachDiagnostics } from '../../shared/operation.mjs'

const text = (key, params) => translate('zh-CN', key, params)

function local(id, family, path = `/data/Proton/${family}/${id}`, managed = true) {
  return { id, family, familyId: null, arch: null, version: id, path, managed, source: managed ? 'SSMT4' : 'Steam',
    packageType: managed ? 'binary' : 'unknown' }
}

test('按稳定来源归组，兼容旧收据和自定义附件标识', () => {
  const renamed = { id: 'ge', name: 'GE-Proton', versions: [], error: null }
  const custom = { id: 'fork', name: 'Fork', versions: [{ id: 'custom-build' }], error: null }
  // 发布滚出远程列表后，来源改名和没有 family 字段的旧收据仍能对应到同一发行版。
  const old = local('ge.1.2', 'Previous name')
  const legacy = local('ge.3.4', '')
  // 自定义脚本不一定使用三段式标识；完整附件 ID 优先于过时的收据名称。
  const release = local('custom-build', 'GE-Proton')
  const archived = local('archived-build', 'Fork')
  const groups = groupProtonVersions([renamed, custom], [old, legacy, release, archived])
  assert.deepEqual(groups.map(group => group.local), [[old, legacy], [release, archived]])
  assert.equal(groups[0].name, renamed.name)
})

test('离线保留受管安装及 Steam 不同路径下的同名版本', () => {
  const managed = local('ge.1.2', 'GE-Proton')
  // 外部目录也可以恰好与受管标识同名，仅有名字不足以关联安装收据。
  const external = ['/steam/a', '/steam/b'].map(path => local(managed.id, '', path, false))
  const groups = groupProtonVersions([], [managed, ...external])
  assert.deepEqual(groups.map(group => group.local), [[managed], external])
  // 没有远程清单时仍展示收据上的家族名，但不能据此生成可安装的发行版。
  assert.equal(groups[0].name, 'GE-Proton')
  assert.equal(groups[0].remote, undefined)
  assert.equal(groups[1].id, '')
})

test('登记的家族 ID 优先于标识前缀、清单附件及重名家族', () => {
  const first = { id: 'prefix', name: 'Fork', versions: [{ id: 'prefix.7.1' }] }
  const second = { id: 'actual', name: 'Fork', versions: [] }
  const entry = { ...local('prefix.7.1', 'Old Fork'), familyId: second.id }
  // 即便另一来源使用旧标识，展示仍服从冻结的来源，而不是远程顺序。
  const online = groupProtonVersions([first, second], [entry])
  assert.deepEqual(online.map(group => group.local), [[], [entry]])
  const [offline] = groupProtonVersions([], [entry])
  assert.equal(offline.id, second.id)
  assert.equal(offline.name, entry.family)
})

test('同标签的两个附件不合并，保留路径、架构与旧源码身份', () => {
  const binary = { ...local('fork.7.1', 'Fork'), version: 'v7', arch: 'x86_64' }
  const source = { ...local('fork.7.2', 'Fork'), version: 'v7', packageType: 'source', missing: true }
  const unique = local('fork.8.1', 'Fork')
  // 缺少架构不推测；只有重复标签需要附上完整附件 ID，普通标签保持简洁。
  assert.deepEqual(localOptions([binary, source, unique], text), [
    { path: binary.path, label: 'v7 · SSMT4 · x86_64 · fork.7.1' },
    { path: source.path, label: 'v7 · SSMT4 · fork.7.2 · 旧版源码包 · 无法核实安装归属' },
    { path: unique.path, label: 'fork.8.1 · SSMT4' },
  ])
})

test('源码只禁新安装；卸载由已登记目录的归属决定', () => {
  const id = 'wine.1.2'
  const binary = { installable: true, error: null }
  const source = { installable: false, error: null }
  assert.equal(canInstallRelease(binary, id, new Set()), true)
  assert.equal(canInstallRelease(binary, id, new Set([id])), false)
  assert.equal(canInstallRelease(source, id, new Set()), false)
  // 同一行的包类型不会授权或阻止删除。损坏的入口不等同于失去所有权。
  const owned = { ...local(id, 'WineHQ'), packageType: 'source' }
  assert.equal(canRemoveLocal(owned), true)
  assert.equal(canRemoveLocal({ ...owned, missing: true }), false)
  assert.equal(canRemoveLocal({ ...owned, managed: false }), false)
})

test('并发版本库变更返回稳定的拒绝原因和运行库名称', async () => {
  const dialog = Promise.withResolvers()
  const page = 'file:///app/index.html'
  let invoke
  const contents = { mainFrame: { url: page }, ipc: { handle: (_name, handler) => { invoke = handler } } }
  const event = { sender: contents, senderFrame: contents.mainFrame }
  const diagnostics = []
  attachDiagnostics(contents, { electron: entry => diagnostics.push(entry) })
  bindVersions(contents, page, { kind: 'proton', choose: () => dialog.promise, log: () => {} })
  // 让首个文件对话框保持未决，覆盖尚未选出路径时就必须生效的版本库锁。
  const pending = invoke(event, 'import')
  const conflict = await invoke(event, 'import')
  dialog.resolve({ canceled: true })
  assert.equal(conflict.errorCode, 'VERSION_LIBRARY_BUSY')
  assert.deepEqual(conflict.errorParams, { kind: 'Proton' })
  assert.deepEqual(await pending, { value: null })
  assert.deepEqual(diagnostics, [])
})
