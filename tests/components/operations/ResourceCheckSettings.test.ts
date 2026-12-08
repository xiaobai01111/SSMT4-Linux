import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import ResourceCheckSettings from '@/components/settings/maintenance/ResourceCheckSettings.vue'
import type { ResourceCheck } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, notice, readText } from './dom'

type Desktop = NonNullable<Window['ssmt4Desktop']>
// 宿主预选的不是第一来源，页面不能以列表顺序替换已选择的来源。
const ready: ResourceCheck = {
  sources: [{ id: 'primary', name: 'Primary' }, { id: 'mirror', name: 'Mirror' }], selected: 'mirror',
  configuration: '/data/resource/sources.toml', preview: null,
  local: { gte: '9007199254740993', resource: '3', kept: '3' }, localGames: { demo: '1.0.3' },
}
// 对比分别提供总索引、普通资源和游戏摘要，汇总不能只数远端版本。
const comparison: ResourceCheck['preview'] = { commit: 'commit-1', available: true,
  remote: { resource: '1.0.0', gte: '9007199254740992', fresh: '1.0.0', 'Game/demo': '1.0.0' }, games: { demo: true } }

function row(scope: ParentNode, name: string) {
  return [...scope.querySelectorAll('tbody tr')].find(element => element.querySelector('th')?.textContent === name)!
}

function group(scope: ParentNode, title: string) {
  return [...scope.querySelectorAll('details')].find(element => element.querySelector('summary strong')?.textContent === title)!
}

test('检测保留点分和大整数版本，差异与同步进度来自宿主回执', async () => {
  const update = Promise.withResolvers<ResourceCheck>()
  const unsubscribe = vi.fn()
  const onResourceProgress = vi.fn<Desktop['onResourceProgress']>().mockReturnValue(unsubscribe)
  const resourceCheck = vi.fn<Desktop['resourceCheck']>().mockResolvedValueOnce(ready)
    .mockResolvedValueOnce({ ...ready, preview: comparison }).mockReturnValueOnce(update.promise)
  const { root } = await mountSurface(ResourceCheckSettings, { globals: { ssmt4Desktop: { resourceCheck, onResourceProgress } } })
  // 初次读取只报告本地清单，不表示与仓库已完成比较。
  await vi.waitFor(() => expect(readText(root, '.index-entry dd')).toEqual(['3']))
  expect(readText(group(root, '游戏资源包'), 'tbody th')).toEqual(['demo'])
  expect(readText(group(root, '通用清单'), 'tbody th')).toEqual(['gte', 'kept'])
  expect(readText(row(root, 'demo'), 'td')).toEqual(['1.0.3'])
  expect(root.querySelector('.settings-subtitle')?.textContent).toBe('4 项资源 · 尚未检测 · 已同步 — · 待同步 —')
  expect(button(root, '更新资源').disabled).toBe(true)

  button(root, '检测资源').click()
  await vi.waitFor(() => expect(button(root, '更新资源').disabled).toBe(false))
  expect(resourceCheck.mock.calls).toEqual([['read'], ['check', 'mirror']])
  // 超过安全整数的相邻版本仍有先后，未登记、未索引和游戏摘要各有不同含义。
  expect(readText(root, '.index-entry dd')).toEqual(['3', '1.0.0', '仓库版本较新'])
  expect(readText(row(root, 'gte'), 'td')).toEqual(['9007199254740993', '9007199254740992', '本地版本较新'])
  expect(readText(row(root, 'fresh'), 'td')).toEqual(['—', '1.0.0', '本地未登记'])
  expect(readText(row(root, 'kept'), 'td')).toEqual(['3', '—', '仓库索引未收录'])
  expect(readText(row(root, 'demo'), 'td')).toEqual(['1.0.3', '1.0.0', '待同步'])
  expect(root.querySelector('.settings-subtitle')?.textContent).toBe('5 项资源 · 已同步 0 · 待同步 3')

  // 更新授权来自检测回执，申请时不能重新指定镜像。
  button(root, '更新资源').click()
  await nextTick()
  expect(resourceCheck).toHaveBeenLastCalledWith('apply')
  expect(button(root, '正在更新资源…').disabled).toBe(true)
  expect(root.querySelector('.overview-progress')?.textContent).toContain('已处理 0 项')
  // 宿主单独推送总量和当前位置；测试通过已登记的回调发送事件。
  const progress = onResourceProgress.mock.calls[0]![0]
  progress({ total: 3 })
  progress({ current: 'resource' })
  await nextTick()
  // 进行中的标记覆盖该行旧的对比状态，直到宿主确认已写入的版本。
  expect(root.querySelector('.index-entry')?.textContent).toContain('同步中')
  expect(root.querySelector('.overview-progress bdi')?.textContent).toBe('总索引')
  expect(root.querySelector('progress')?.max).toBe(3)
  progress({ finished: 'resource', version: '1.0.0' })
  await nextTick()
  expect(root.querySelector('progress')?.value).toBe(1)
  expect(readText(root, '.index-entry dd')).toEqual(['1.0.0', '1.0.0', '已同步'])
  // 进度每一项完成后才登记；登记本身仍需等最终回执。
  progress({ finished: 'fresh', version: '1.0.0' })
  progress({ finished: 'Game/demo', version: null })
  await nextTick()
  expect(button(root, '正在登记资源…').disabled).toBe(true)
  expect(readText(row(root, 'demo'), 'td')).toEqual(['1.0.0', '1.0.0', '已同步'])

  update.resolve({ ...ready, local: { ...ready.local, resource: '1.0.0', fresh: '1.0.0' },
    localGames: { demo: '1.0.0' }, preview: { ...comparison, games: { demo: false }, available: false }, changed: true })
  await vi.waitFor(() => expect(notice('资源已更新。')).toBeDefined())
  // 收到终态才撤销进度监听，防止下一次更新混入旧批次事件。
  expect(unsubscribe).toHaveBeenCalledExactlyOnceWith()
  expect(root.querySelector('progress')).toBeNull()
  expect(button(root, '更新资源').disabled).toBe(true)
})

test('同名游戏和普通清单按宿主键归组，收起后仍能看到待同步和失败项', async () => {
  const done = Promise.withResolvers<ResourceCheck>()
  // 这个新游戏只在仓库中存在，显示名恰好与另一个待登记的普通清单相同。
  const preview = { ...comparison, remote: { ...comparison.remote, 'Game/fresh': '2.0.0' }, games: { ...comparison.games, fresh: true } }
  const resourceCheck = vi.fn<Desktop['resourceCheck']>().mockResolvedValueOnce({ ...ready, preview })
    .mockReturnValueOnce(done.promise)
  const onResourceProgress = vi.fn<Desktop['onResourceProgress']>().mockReturnValue(vi.fn())
  const { root } = await mountSurface(ResourceCheckSettings, { globals: { ssmt4Desktop: { resourceCheck, onResourceProgress } } })
  await vi.waitFor(() => expect(button(root, '更新资源').disabled).toBe(false))
  const games = group(root, '游戏资源包'), manifests = group(root, '通用清单')
  expect(readText(row(games, 'fresh'), 'td')).toEqual(['—', '2.0.0', '待同步'])
  expect(readText(row(manifests, 'fresh'), 'td')).toEqual(['—', '1.0.0', '本地未登记'])
  manifests.querySelector('summary')!.click()
  expect(manifests.open).toBe(false)
  expect(manifests.querySelector('summary')?.textContent).toContain('待同步 1')
  button(root, '更新资源').click()
  // 先接收一个成功项再进入下一项，终态失败只覆盖正在处理的项。
  const signal = onResourceProgress.mock.calls[0]![0]
  signal({ total: 4 })
  signal({ finished: 'resource', version: '1.0.0' })
  signal({ current: 'fresh' })
  // 服务器在下一项失败；成功项留下实际版本，失败项不被算作已同步。
  done.resolve({ ...ready, error: 'could not register fresh item', errorCode: 'RESOURCE_OPERATION_FAILED', operationId: 'a-4-2' })
  await vi.waitFor(() => expect(notice('资源操作失败。 [诊断 a-4-2]')).toBeDefined())
  expect(readText(root, '.index-entry dd')).toEqual(['1.0.0', '1.0.0', '已同步'])
  expect(manifests.open).toBe(false)
  expect(manifests.querySelector('summary')?.textContent).toContain('同步失败 1')
  expect(games.querySelector('summary')?.textContent).toContain('待同步 2')
  expect(readText(row(manifests, 'fresh'), 'td')).toEqual(['—', '1.0.0', '同步失败'])
  expect(root.querySelector('.overview-progress')?.textContent).toContain('已处理 1 / 4 项')
  expect(button(root, '更新资源').disabled).toBe(true)
})
