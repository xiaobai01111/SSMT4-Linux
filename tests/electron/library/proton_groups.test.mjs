import assert from 'node:assert/strict'
import test from 'node:test'
import { groupProtonVersions, localOptions, releaseAction } from '../../../src/features/runtime/proton.ts'
import { translate } from '../../../src/shared/translate.ts'

import { validVersionKind, validVersionStorage } from '../../../src/shared/downloads.ts'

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

test('优先显示宿主对本地附件的回执，不从发行版或包类型推断安装资格', () => {
  const id = 'wine.1.2'
  const source = { installable: true, error: null }
  // 旧目录缺少操作，或本地扫描尚未确认，均不可沿用旧的可安装推断。
  const binary = { ...source, releaseActions: { [id]: 'install' } }
  assert.equal(releaseAction(source, id, {}), undefined)
  assert.equal(releaseAction(binary, id, undefined), undefined)
  assert.equal(releaseAction(binary, id, {}), 'install')
  assert.equal(releaseAction(binary, id, { [id]: 'installed' }), 'installed')
  assert.equal(releaseAction(binary, id, { [id]: 'blocked' }), 'blocked')
  assert.equal(releaseAction({ ...source, releaseActions: { [id]: 'blocked' } }, id, {}), 'blocked')
})


test('公开版本标识与历史任务的持久标识使用各自的校验边界', () => {
  // 桥只检查公开请求的语法，正式权限及存储身份仍由宿主声明决定。
  assert.ok(validVersionKind('a'.repeat(80)))
  assert.ok(!validVersionStorage('a'.repeat(80)))
  assert.ok(validVersionKind('launcher_installer'))
  assert.ok(!validVersionStorage('launcher_installer'))
  assert.ok(validVersionStorage('sample-stack'))
  for (const invalid of ['constructor', 'a/b', 'demo\n', 'a'.repeat(97)]) {
    assert.ok(!validVersionKind(invalid))
    assert.ok(!validVersionStorage(invalid))
  }
})
