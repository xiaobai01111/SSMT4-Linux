import { afterEach, beforeEach, expect, onTestFinished, test, vi } from 'vitest'
import { computed, createApp, h, nextTick, reactive, ref, watch } from 'vue'
import { translate } from '../../../src/shared/translate.ts'
import GameReleasePicker from '@/components/games/install/GameReleasePicker.vue'

const defaultRelease = { channel: 'local', quality: 'standard', version: '1.0' }
const selectedRelease = { channel: 'global', quality: 'hd', version: '3.0' }
const options = {
  folder: 'game', revision: 'initial', default: defaultRelease,
  // 国际服只有一种画质但有两个版本，用于区分自动补齐与手动选择。
  releases: [defaultRelease, { ...selectedRelease, version: '2.0' }, selectedRelease],
}

afterEach(() => vi.unstubAllGlobals())
beforeEach(() => {
  // 独立挂载不经过 Nuxt 的自动导入；保留真实 Vue 响应性与翻译，只固定语言。
  vi.stubGlobal('computed', computed)
  vi.stubGlobal('reactive', reactive)
  vi.stubGlobal('watch', watch)
  vi.stubGlobal('useUiText', () => (key: string) => translate('zh-CN', key))
})

function mountPicker() {
  const root = document.createElement('div')
  const releases = ref(options)
  const enqueue = vi.fn()
  // 经由父级响应式状态更新真实组件的 props，以复现资源刷新。
  const app = createApp(() => h(GameReleasePicker, {
    gameId: 'game', options: releases.value, pending: false, onEnqueue: enqueue,
  }))
  app.mount(root)
  onTestFinished(() => app.unmount())
  return { selects: root.querySelectorAll('select'), install: root.querySelector('button')!, releases, enqueue }
}

async function select(control: HTMLSelectElement, value: string) {
  // 赋值本身不会触发原生 change，需发送与用户选择相同的事件。
  control.value = value
  control.dispatchEvent(new Event('change'))
  await nextTick()
}

test('切换区服补齐唯一画质，旧版本失效后必须重选才能安装', async () => {
  const { selects: [channel, quality, version], install, enqueue } = mountPicker()
  expect(version.value).toBe(defaultRelease.version)
  expect(install.disabled).toBe(false)

  await select(channel, selectedRelease.channel)
  expect(quality.value).toBe(selectedRelease.quality)
  // 占位项取代旧版本，不能用上一组字段组合发起安装。
  expect(version.selectedOptions[0]?.disabled).toBe(true)
  expect(install.disabled).toBe(true)

  await select(version, selectedRelease.version)
  expect(install.disabled).toBe(false)
  install.click()
  expect(enqueue).toHaveBeenCalledExactlyOnceWith(selectedRelease)
})

test('同一修订的刷新保留手动选择，资源修订变化后恢复默认项', async () => {
  const { selects: [channel, , version], releases } = mountPicker()
  await select(channel, selectedRelease.channel)
  await select(version, selectedRelease.version)

  // 状态轮询返回新对象，不能仅凭对象引用变化就覆盖用户选择。
  releases.value = { ...options }
  await nextTick()
  expect(channel.value).toBe(selectedRelease.channel)
  expect(version.value).toBe(selectedRelease.version)

  // 同一游戏的资源重新发布也会切换修订，不必更换游戏才能应用默认项。
  releases.value = { ...options, revision: 'next' }
  await nextTick()
  expect(channel.value).toBe(defaultRelease.channel)
  expect(version.value).toBe(defaultRelease.version)
})
