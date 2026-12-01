import { expect, test, vi } from 'vitest'
import { h, nextTick, ref } from 'vue'
import GamePathInput from '../../../src/components/games/GamePathInput.vue'
import type { GamePathKind, GamePathReply } from '../../../src/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, enter, notice, t } from './fixtures'

const inherited = '/managed/game.exe'

async function mountPath(chooseGamePath?: (kind: GamePathKind) => Promise<GamePathReply>) {
  // 父级接收模型值；继承路径只存在于输入框显示层。
  const model = ref('')
  const { root } = await mountSurface({ render: () => h(GamePathInput, {
    label: 'Executable', kind: 'file', defaultPath: inherited, defaultLabel: 'managed',
    modelValue: model.value, 'onUpdate:modelValue': (value: string) => { model.value = value },
  }) }, { globals: { ssmt4Desktop: chooseGamePath ? { chooseGamePath } : undefined } })
  return { root, model, input: root.querySelector('input')! }
}

test('继承路径仅供显示，清空可继续输入而不会把默认值保存为自定义路径', async () => {
  const { root, model, input } = await mountPath()
  expect(input.value).toBe(inherited)
  expect(root.querySelector('label')?.textContent).toContain('managed')
  // 浏览器没有原生文件权限，手工录入不能因此被隐藏。
  expect(root.querySelector('button')).toBeNull()
  expect(input.placeholder).toBe(t('game.path.browserManualEntry'))
  input.focus()
  await enter(input, '/new/game.exe')
  expect(model.value).toBe('/new/game.exe')
  // 焦点内的清空要保留空值，失焦后才回显登记路径。
  await enter(input, '')
  expect(input.value).toBe('')
  input.blur()
  await nextTick()
  expect(input.value).toBe(inherited)
  expect(model.value).toBe('')
})

test('文件选择器等待回执，取消或失败都不能覆盖已有文本', async () => {
  const reply = Promise.withResolvers<GamePathReply>()
  const choose = vi.fn<(kind: GamePathKind) => Promise<GamePathReply>>()
    .mockReturnValueOnce(reply.promise)
    .mockResolvedValueOnce({ status: 'canceled' })
    .mockResolvedValueOnce({ status: 'unavailable', error: 'private native detail' })
  const { root, model, input } = await mountPath(choose)
  const browse = button(root, 'game.path.browse')
  // 同一次宿主选择未完成前不能打开第二个文件对话框。
  browse.click()
  await nextTick()
  expect(browse.disabled).toBe(true)
  browse.click()
  expect(choose).toHaveBeenCalledExactlyOnceWith('file')
  // 所选完整路径保留空格，确认后才进入草稿。
  reply.resolve({ status: 'selected', path: '/disk/My Games/game.exe' })
  await vi.waitFor(() => expect(input.value).toBe('/disk/My Games/game.exe'))
  expect(model.value).toBe(input.value)

  // 不可用是错误，主动取消只是回执，两者都保留刚选择的绝对路径。
  browse.click()
  await notice(t('game.path.selectionCanceled'))
  expect(input.value).toBe('/disk/My Games/game.exe')
  browse.click()
  const failure = await notice(t('game.path.selectionFailed'))
  expect(failure.textContent).not.toContain('private native detail')
  expect(model.value).toBe('/disk/My Games/game.exe')
  expect(browse.disabled).toBe(false)
})
