import { ElNotification } from 'element-plus'
import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import MigotoSettings from '@/components/settings/migoto/MigotoSettings.vue'
import type { GamePathKind, GamePathReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { action, at, desktopMigoto, expectFailure, failure, field, options, t } from './fixtures'

test('路径选择确认前不改草稿；取消与宿主故障保留原路径', async () => {
  const migoto = desktopMigoto()
  const pending = Promise.withResolvers<GamePathReply>()
  // 路径确认发生在系统选择器，按打开按钮不能视作确认。
  const chooseGamePath = vi.fn<(kind: GamePathKind) => Promise<GamePathReply>>()
    .mockReturnValueOnce(pending.promise)
    .mockResolvedValueOnce({ status: 'unavailable', ...failure })
    .mockResolvedValueOnce({ status: 'selected', path: '/fixtures/new-bridge.exe' })
    .mockResolvedValueOnce({ status: 'selected', path: '/fixtures/importer' })
  const { root } = await mountSurface(MigotoSettings, { globals: { ssmt4Desktop: { modManagement: migoto, chooseGamePath } } })
  onTestFinished(async () => {
    // 通知挂在 document.body，不随设置组件一同卸载。
    ElNotification.closeAll()
    await vi.waitFor(() => expect(document.querySelector('.el-notification')).toBeNull())
  })
  const executable = await vi.waitFor(() => field<HTMLInputElement>(root, 'migoto.bridge.executable'))
  const browse = at<HTMLButtonElement>(executable.closest('.editor-field')!, 'button')
  const save = action(root, 'migoto.actions.save')

  // 选择器占用期间阻止同一字段再发 IPC，避免多个窗口争写同一草稿。
  browse.click()
  await nextTick()
  expect(browse.disabled).toBe(true)
  browse.click()
  expect(chooseGamePath).toHaveBeenCalledExactlyOnceWith('file')
  expect(executable.value).toBe(options.executable)
  expect(save.disabled).toBe(true)

  // 主动取消应得到取消提示，而不是表单变脏或显示系统故障。
  pending.resolve({ status: 'canceled' })
  await vi.waitFor(() => expect(document.querySelector('.el-notification')?.textContent).toContain(t('game.path.selectionCanceled')))
  expect(executable.value).toBe(options.executable)
  expect(save.disabled).toBe(true)
  browse.click()
  await vi.waitFor(() => expectFailure(document.body, 'game.path.selectionFailed'))
  expect(executable.value).toBe(options.executable)

  // 只有明确选择的路径才形成待保存修改；两个选择器还要向宿主传正确的路径类型。
  browse.click()
  await vi.waitFor(() => expect(executable.value).toBe('/fixtures/new-bridge.exe'))
  expect(root.textContent).toContain(t('migoto.deployment.bridgeUnsaved'))
  // 包目录与 Bridge 文件采用不同类型，确认路径只更新发起选择的字段。
  const directory = field<HTMLInputElement>(root, 'migoto.paths.packageDirectory')
  at<HTMLButtonElement>(directory.closest('.editor-field')!, 'button').click()
  await vi.waitFor(() => expect(directory.value).toBe('/fixtures/importer'))
  expect(chooseGamePath.mock.calls).toEqual([['file'], ['file'], ['file'], ['directory']])
  expect(save.disabled).toBe(false)
  expect(migoto.save).not.toHaveBeenCalled()
})
