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
  remote: { resource: '1.0.0', gte: '9007199254740992', fresh: '1.0.0', 'Game/demo': '1.0.0' },
  statuses: { resource: 'remoteNewer', gte: 'localNewer', fresh: 'notRegistered', 'Game/demo': 'pending', kept: 'notIndexed' } }

function row(scope: ParentNode, name: string) {
  return [...scope.querySelectorAll('tbody tr')].find(element => element.querySelector('th')?.textContent === name)!
}

function group(scope: ParentNode, title: string) {
  return [...scope.querySelectorAll('details')].find(element => element.querySelector('summary strong')?.textContent === title)!
}

test('活动声明损坏时显示随包版本，没有在线来源仍能回滚', async () => {
  const runtimeUpdates = vi.fn<Desktop['runtimeUpdates']>()
    .mockResolvedValueOnce({ status: { configured: false, verified: false, version: '1.0.0', rollback: true, error: '运行快照摘要不匹配' } })
    .mockResolvedValueOnce({ status: { configured: false, version: '1.2.0', restart: true, sourceError: '随包资源来源配置无效' } })
  const resourceCheck = vi.fn<Desktop['resourceCheck']>().mockResolvedValue({ ...ready, error: '运行快照摘要不匹配' })
  const { root } = await mountSurface(ResourceCheckSettings, { globals: { ssmt4Desktop: { resourceCheck, runtimeUpdates } } })
  const runtime = root.querySelector('[aria-labelledby="runtime-update-heading"]')!
  // 普通检查失败与独立维护入口分别回执，错误的版本不能当作本窗口已使用的版本。
  await vi.waitFor(() => expect(readText(runtime, 'dt')).toEqual(['随包版本']))
  expect(runtime.querySelector('[role="alert"]')?.textContent).toContain('运行快照摘要不匹配')
  expect(runtime.textContent).toContain('未登记支持在线更新运行声明的资源来源')
  expect(readText(runtime, 'button')).toEqual(['恢复上一版本'])
  // 回滚只改变宿主下次启动选择，当前窗口仍使用启动时的声明。
  button(runtime, '恢复上一版本').click()
  await vi.waitFor(() => expect(readText(runtime, 'dt')).toEqual(['下次启动版本']))
  expect(readText(runtime, 'dd')).toEqual(['1.2.0'])
  expect(runtime.textContent).toContain('完全退出应用后重新启动')
  // 来源配置诊断仍供维护参考，已成功的离线回滚不应变成操作失败。
  expect(readText(runtime, '[role="status"]')).toContain('随包资源来源配置无效')
  expect(runtime.querySelector('[role="alert"]')).toBeNull()
  expect(runtimeUpdates.mock.calls).toEqual([['status'], ['rollback']])
})

test('同版资源修订和回滚后的主动重新应用显示不同操作', async () => {
  const status = { configured: true, version: '1.0.0', rollback: false }
  const preview = { version: status.version, available: true }
  const runtimeUpdates = vi.fn<Desktop['runtimeUpdates']>()
    .mockResolvedValueOnce({ status })
    .mockResolvedValueOnce({ status, preview })
    .mockResolvedValueOnce({ status: { ...status, held: true }, preview })
    .mockResolvedValueOnce({ status: { ...status, restart: true } })
  const { root } = await mountSurface(ResourceCheckSettings, { globals: { ssmt4Desktop: { runtimeUpdates } } })
  const runtime = root.querySelector('[aria-labelledby="runtime-update-heading"]')!
  await vi.waitFor(() => expect(button(runtime, '检测资源').disabled).toBe(false))
  button(runtime, '检测资源').click()
  await vi.waitFor(() => expect(runtime.textContent).toContain('版本号未变'))
  // 重查发现已回滚的内容时，必须明确告诉用户点击后会重新安装。
  button(runtime, '检测资源').click()
  await vi.waitFor(() => expect(runtime.textContent).toContain('自动更新将跳过'))
  button(runtime, '重新应用已回滚内容').click()
  await vi.waitFor(() => expect(runtime.textContent).not.toContain('自动更新将跳过'))
  expect(runtimeUpdates.mock.calls).toEqual([['status'], ['check'], ['check'], ['apply']])
})

test('再次检测缺少入口时撤下旧预览并保留离线回滚', async () => {
  const error = '资源仓库的该提交尚未提供 Runtime/sources.toml'
  const status = { configured: true, version: '1.0.0', rollback: true }
  const runtimeUpdates = vi.fn<Desktop['runtimeUpdates']>()
    .mockResolvedValueOnce({ status })
    .mockResolvedValueOnce({ status, preview: { version: '1.3.0', available: true } })
    .mockResolvedValueOnce({ error })
    .mockResolvedValueOnce({ status: { configured: true, version: '0.9.0', restart: true } })
  const { root } = await mountSurface(ResourceCheckSettings, { globals: { ssmt4Desktop: { runtimeUpdates } } })
  const runtime = root.querySelector('[aria-labelledby="runtime-update-heading"]')!
  // 当前安装包能联系已登记来源；缺少文件是本次远端检查的结果。
  await vi.waitFor(() => expect(button(runtime, '检测资源').disabled).toBe(false))
  button(runtime, '检测资源').click()
  await vi.waitFor(() => expect(button(runtime, '更新资源').disabled).toBe(false))
  expect(readText(runtime, 'dd')).toEqual(['1.0.0', '1.3.0'])
  // 再检测会消费旧票据。失败回执不能保留与旧票据绑定的远端版本或更新操作。
  button(runtime, '检测资源').click()
  await vi.waitFor(() => expect(runtime.querySelector('[role="alert"]')?.textContent).toBe(error))
  expect(runtime.textContent).not.toContain('未登记支持在线更新运行声明的资源来源')
  expect(readText(runtime, 'dd')).toEqual(['1.0.0'])
  expect(button(runtime, '更新资源').disabled).toBe(true)
  // 缺少远端入口文件不影响宿主已保存的本地回滚版本。
  button(runtime, '恢复上一版本').click()
  await vi.waitFor(() => expect(readText(runtime, 'dd')).toEqual(['0.9.0']))
  expect(runtimeUpdates.mock.calls).toEqual([['status'], ['check'], ['check'], ['rollback']])
})

test('总索引同版时较新的已登记子项不算待同步，摘要和通知与按钮一致', async () => {
  // 保留可看到的远端版本差异，按宿主给出的准入结果展示原因。
  const local = { resource: '3', a: '1', b: '1', c: '1', d: '1' }
  const initial = { ...ready, local, localGames: {} }
  const preview: ResourceCheck['preview'] = { commit: 'same-index', available: false, remote: { ...local, d: '2' },
    statuses: { resource: 'synced', a: 'synced', b: 'synced', c: 'synced', d: 'indexBlocked' } }
  const resourceCheck = vi.fn<Desktop['resourceCheck']>().mockResolvedValueOnce(initial).mockResolvedValueOnce({ ...initial, preview })
  const { root } = await mountSurface(ResourceCheckSettings, { globals: { ssmt4Desktop: { resourceCheck } } })
  await vi.waitFor(() => expect(button(root, '检测资源').disabled).toBe(false))
  button(root, '检测资源').click()
  await vi.waitFor(() => expect(notice('当前资源无需更新。')).toBeDefined())
  expect(readText(row(root, 'd'), 'td')).toEqual(['1', '2', '受总索引版本限制'])
  expect(root.querySelector('.settings-subtitle')?.textContent).toBe('5 项资源 · 已同步 4 · 待同步 0')
  expect(button(root, '更新资源').disabled).toBe(true)
})

test('另一入口已交付同版游戏，过期更新被拒绝后撤下旧对比', async () => {
  const preview: ResourceCheck['preview'] = { commit: 'game', available: true, remote: { 'Game/demo': '7' },
    statuses: { 'Game/demo': 'pending' } }
  // 仅内容摘要发生变化，版本相等不能维持原先的待同步判断。
  const local = { ...ready, local: {}, localGames: { demo: '7' } }
  const resourceCheck = vi.fn<Desktop['resourceCheck']>().mockResolvedValueOnce({ ...local, preview })
    .mockResolvedValueOnce({ ...local, errorCode: 'RESOURCE_CHECK_REQUIRED' })
  const onResourceProgress = vi.fn<Desktop['onResourceProgress']>().mockReturnValue(vi.fn())
  const { root } = await mountSurface(ResourceCheckSettings, { globals: { ssmt4Desktop: { resourceCheck, onResourceProgress } } })
  await vi.waitFor(() => expect(button(root, '更新资源').disabled).toBe(false))
  expect(readText(row(root, 'demo'), 'td')).toEqual(['7', '7', '待同步'])
  button(root, '更新资源').click()
  await vi.waitFor(() => expect(notice('请先检测资源。')).toBeDefined())
  expect(readText(row(root, 'demo'), 'td')).toEqual(['7'])
  expect(button(root, '更新资源').disabled).toBe(true)
})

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
    localGames: { demo: '1.0.0' }, preview: { ...comparison, available: false,
      statuses: { ...comparison.statuses, resource: 'synced', fresh: 'synced', 'Game/demo': 'synced' } }, changed: true })
  await vi.waitFor(() => expect(notice('资源已更新。')).toBeDefined())
  // 收到终态才撤销进度监听，防止下一次更新混入旧批次事件。
  expect(unsubscribe).toHaveBeenCalledExactlyOnceWith()
  expect(root.querySelector('progress')).toBeNull()
  expect(button(root, '更新资源').disabled).toBe(true)
})

test('同名游戏和普通清单按宿主键归组，收起后仍能看到待同步和失败项', async () => {
  const done = Promise.withResolvers<ResourceCheck>()
  // 这个新游戏只在仓库中存在，显示名恰好与另一个待登记的普通清单相同。
  const preview: ResourceCheck['preview'] = { ...comparison, remote: { ...comparison.remote, 'Game/fresh': '2.0.0' },
    statuses: { ...comparison.statuses, 'Game/fresh': 'pending' } }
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
