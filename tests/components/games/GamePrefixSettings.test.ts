import { expect, test, vi } from 'vitest'
import { h, nextTick, ref } from 'vue'
import GamePrefixSettings from '../../../src/components/games/profile/GamePrefixSettings.vue'
import type { GamePrefixAction, IpcFailure } from '../../../src/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, enter, installed, notice, t } from './fixtures'

async function mountPrefix() {
  const model = ref(''), synchronized = ref(true), managed = ref({ ...installed })
  // 安装登记与草稿分开变化，便于模拟移动磁盘在编辑期间失联。
  const run = vi.fn<(action: GamePrefixAction, id: string, path: string) => Promise<{ value: { path: string } } | IpcFailure>>()
  const receipt = vi.fn(), clipboard = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue(undefined)
  const { root } = await mountSurface({ render: () => h(GamePrefixSettings, {
    modelValue: model.value, 'onUpdate:modelValue': (value: string) => { model.value = value },
    gameId: 'atlas', synchronized: synchronized.value, managed: managed.value, showPicker: true, onReceipt: receipt,
  }) }, { globals: { ssmt4Desktop: { gameProfiles: { prefix: run } } } })
  return { root, synchronized, managed, run, receipt, clipboard }
}

test('复制与打开现有 Prefix，备份与重建分别采用宿主返回的路径', async () => {
  const { root, run, receipt, clipboard } = await mountPrefix()
  // 无自定义 Prefix 时，复制和打开都应操作已登记的目录。
  button(root, 'game.prefix.copyPath').click()
  await vi.waitFor(() => expect(receipt).toHaveBeenCalledWith('game.prefix.copied'))
  expect(clipboard).toHaveBeenCalledWith(installed.prefix)
  run.mockResolvedValueOnce({ value: { path: installed.prefix } })
  button(root, 'game.prefix.open').click()
  await vi.waitFor(() => expect(receipt).toHaveBeenCalledWith('game.prefix.opened'))
  expect(run).toHaveBeenLastCalledWith('open-prefix', 'atlas', installed.prefix)

  // 备份尚未返回时不给其他宿主操作抢占同一目录。
  const backup = Promise.withResolvers<{ value: { path: string } }>()
  run.mockReturnValueOnce(backup.promise)
  button(root, 'game.prefix.backup').click()
  await nextTick()
  expect(button(root, 'game.prefix.open').disabled).toBe(true)
  expect(root.querySelector('[role="status"]')?.textContent).toBe(t('game.prefix.working'))
  backup.resolve({ value: { path: '/backups/atlas-old' } })
  await notice(t('game.prefix.backedUp'))
  // 成功文案不能替代路径回执；界面应保留可定位的备份位置。
  expect(run).toHaveBeenLastCalledWith('backup-prefix', 'atlas', installed.prefix)
  expect(root.querySelector('bdi')?.textContent).toBe('/backups/atlas-old')

  // 首次取消不得发送任何重建请求；真正提交仍使用受管路径。
  button(root, 'game.prefix.rebuild').click()
  await nextTick()
  button(root, 'game.common.cancel').click()
  await nextTick()
  expect(run).toHaveBeenCalledTimes(2)
  button(root, 'game.prefix.rebuild').click()
  await nextTick()
  run.mockResolvedValueOnce({ value: { path: '/backups/before-rebuild' } })
  button(root, 'game.prefix.confirmRebuild').click()
  await notice(t('game.prefix.rebuilt'))
  expect(run).toHaveBeenLastCalledWith('rebuild-prefix', 'atlas', installed.prefix)
  expect(root.querySelector('bdi')?.textContent).toBe('/backups/before-rebuild')
})

test('拒绝离线和未保存的管理操作，路径变化使旧的重建确认失效', async () => {
  // 失去安装登记的可用性必须撤销已经打开的破坏性确认。
  const { root, managed, synchronized, run } = await mountPrefix()
  button(root, 'game.prefix.rebuild').click()
  await nextTick()
  expect(root.querySelector('[role="group"]')).not.toBeNull()
  managed.value.online = false
  await notice(t('game.prefix.managedOffline'))
  expect(root.querySelector('[role="group"]')).toBeNull()
  expect(button(root, 'game.prefix.backup').disabled).toBe(true)
  expect(run).not.toHaveBeenCalled()

  // 已保存自定义 Prefix 可打开，但不会解锁仅适用于受管目录的重建。
  synchronized.value = false
  await enter(root.querySelector('input:not([readonly])')!, '/custom/prefix')
  expect(root.textContent).toContain(t('game.prefix.saveToManage'))
  expect(button(root, 'game.prefix.open').disabled).toBe(true)
  synchronized.value = true
  await nextTick()
  expect(button(root, 'game.prefix.rebuild').disabled).toBe(true)
  // 命令拒绝的实际原因可见，不能把请求已发出当作打开成功。
  run.mockResolvedValueOnce({ error: '测试：不能打开此 Prefix' })
  button(root, 'game.prefix.open').click()
  await notice('测试：不能打开此 Prefix')
  expect(run).toHaveBeenCalledExactlyOnceWith('open-prefix', 'atlas', '/custom/prefix')
})
