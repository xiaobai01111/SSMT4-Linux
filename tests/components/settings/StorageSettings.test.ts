import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import StorageSettings from '@/components/settings/general/StorageSettings.vue'
import type { StorageSnapshot } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, failure, notice, operationId, t } from './fixtures'

type StorageBridge = NonNullable<Window['ssmt4Desktop']>['storage']
// 日志留在独立目录，用不同路径让夹具区分迁移目标和当前状态。
const active = { data: '/var/app/data', config: '/var/app/config', logs: '/var/app/logs' }
const initial: StorageSnapshot = { active, next: active, overrides: { data: null, config: null }, pending: false, error: null }
// 已选目录只更新待迁移目的地，生效位置必须等重启后由宿主重新读取。
const move = { ...initial, next: { ...active, data: '/mnt/new/data', config: '/mnt/new/data/config' },
  overrides: { data: '/mnt/new/data', config: null }, pending: true }

async function mountStorage(storage: StorageBridge) {
  const { root } = await mountSurface(StorageSettings, { globals: { ssmt4Desktop: { storage } } })
  return { root, control: (id: string) => root.querySelector<HTMLButtonElement>('#' + id)!,
    path: (key: string) => root.querySelector('#path-' + key)?.textContent?.trim() }
}

// 让选择器保持打开，测试不同按钮共享的宿主互斥状态。
test('选择目录锁定两行，显示待迁移目标而不切换当前目录', async () => {
  const selecting = Promise.withResolvers<{ state: StorageSnapshot }>()
  const storage = vi.fn<StorageBridge>().mockResolvedValueOnce({ state: initial })
    .mockReturnValueOnce(selecting.promise).mockResolvedValueOnce({ state: initial })
  const { root, control, path } = await mountStorage(storage)
  await vi.waitFor(() => expect(path('data')).toBe(active.data))
  control('choose-data').click()
  await nextTick()
  expect(control('choose-config').disabled).toBe(true)
  control('choose-config').click()
  expect(storage.mock.calls).toEqual([['read'], ['choose', 'data']])

  selecting.resolve({ state: move })
  await notice(t('settings.storage.restartWarning'))
  // 配置跟随主目录；两行同时提示下一次启动的路径，但当前路径不能跳变。
  expect(path('data')).toBe(active.data)
  expect(path('config')).toBe(active.config)
  expect(root.textContent).toContain(t('settings.storage.migrationDestination', { path: move.next.config }))
  // 有覆写才有重置入口，恢复默认不是立即搬动文件。
  expect(control('reset-data').disabled).toBe(false)
  control('reset-data').click()
  await vi.waitFor(() => expect(control('restart-storage')).toBeNull())
  expect(control('reset-data')).toBeNull()
  expect(storage).toHaveBeenLastCalledWith('reset', 'data')
})

test('重启失败保留待迁移计划；取消后清除待迁移操作', async () => {
  const storage = vi.fn<StorageBridge>().mockResolvedValueOnce({ state: move })
    .mockResolvedValueOnce(failure('另一个实例仍在运行')).mockResolvedValueOnce({ state: initial })
  const { root, control } = await mountStorage(storage)
  await vi.waitFor(() => expect(control('restart-storage')).not.toBeNull())
  // 重启请求真实发往宿主，不能只关闭操作按钮当作成功。
  control('restart-storage').click()
  await notice('另一个实例仍在运行 [诊断 ' + operationId + ']')
  // 失败的重启并不代表用户取消，也不应隐藏可恢复的迁移任务。
  expect(root.textContent).toContain(move.next.data)
  expect(control('cancel-storage').disabled).toBe(false)
  control('cancel-storage').click()
  await vi.waitFor(() => expect(control('cancel-storage')).toBeNull())
  expect(root.textContent).not.toContain(move.next.data)
  expect(storage.mock.calls).toEqual([['read'], ['restart'], ['cancel']])
})

test('加载、读取失败和历史迁移错误分别呈现，成功重读恢复选择', async () => {
  const reading = Promise.withResolvers<null>()
  const problem = '/mnt/occupied/config'
  // 宿主返回稳定错误代码和目录参数，页面应保留诊断号而不显示原文。
  const failed = { ...initial, ...failure('宿主非空错误'), errorCode: 'STORAGE_DESTINATION_NOT_EMPTY', errorParams: { path: problem } }
  const storage = vi.fn<StorageBridge>().mockReturnValueOnce(reading.promise)
    .mockResolvedValueOnce({ state: failed })
  const { control, path } = await mountStorage(storage)
  expect(path('config')).toBe(t('settings.storage.loading'))
  expect(control('choose-config').disabled).toBe(true)
  // 从未读到快照时占位要从“加载”变成“未知”，不能一直等待。
  reading.resolve(null)
  const alert = await notice(t('storage.operationFailed'))
  expect(path('config')).toBe('—')
  button(alert, 'settings.storage.reload').click()
  const history = await notice(t('storage.destinationNotEmpty', { path: problem }))
  expect(history.textContent).toContain(operationId)
  expect(history.textContent).not.toContain('宿主非空错误')
  // 已有权威快照的历史错误不提供无意义重试，也不禁用新选择。
  expect(history.textContent).not.toContain(t('settings.storage.reload'))
  expect(path('config')).toBe(active.config)
  expect(control('choose-config').disabled).toBe(false)
})
