import { afterEach, beforeEach, expect, onTestFinished, test, vi } from 'vitest'
import { computed, createApp, h, nextTick, onMounted, ref, shallowRef, useId, watch } from 'vue'
import { translate } from '../../locales/translate.mjs'
import GameLaunchSettings from '../../src/components/games/GameLaunchSettings.vue'
import { useFeedbackNotice } from '../../src/composables/useFeedbackNotice'
import { useGameCommandPreview } from '../../src/composables/useGameCommandPreview'
import { useGameLaunchPaths } from '../../src/composables/useGameLaunchPaths'
import { launchDefaults, type GameLaunch } from '../../src/game-settings/launch'
import { runtimeDefaults } from '../../src/game-settings/runtime'

beforeEach(() => {
  // 独立挂载没有 Nuxt 自动导入；命令预览和路径解析仍使用实际 composable。
  vi.stubGlobal('computed', computed)
  vi.stubGlobal('nextTick', nextTick)
  vi.stubGlobal('onMounted', onMounted)
  vi.stubGlobal('ref', ref)
  vi.stubGlobal('shallowRef', shallowRef)
  vi.stubGlobal('useId', useId)
  vi.stubGlobal('watch', watch)
  vi.stubGlobal('useFeedbackNotice', useFeedbackNotice)
  vi.stubGlobal('useGameCommandPreview', useGameCommandPreview)
  vi.stubGlobal('useGameLaunchPaths', useGameLaunchPaths)
  vi.stubGlobal('useUiText', () => (key: string, params?: Record<string, string | number>) => translate('zh-CN', key, params))
})

afterEach(() => {
  // 假时钟只用于预览竞态用例，不能影响其他组件的过渡动画或轮询。
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

function mountLaunch(draft: Partial<GameLaunch>) {
  // 占位符按钮插入后会恢复焦点，输入框必须是文档内的节点。
  const root = document.body.appendChild(document.createElement('div'))
  const launch = ref({ ...launchDefaults(), ...draft })
  const runtime = runtimeDefaults()
  // 由父级接收到的模型保存结果也必须正确，不能只改输入框显示。
  const app = createApp(() => h(GameLaunchSettings, {
    gameId: 'game', runtime, synchronized: true, modelValue: launch.value,
    'onUpdate:modelValue': (value: GameLaunch) => { launch.value = value },
  }))
  app.mount(root)
  onTestFinished(() => { app.unmount(); root.remove() })
  return { root, launch, args: root.querySelector<HTMLInputElement>('input[placeholder^="mangohud"]')! }
}

function enter(input: HTMLInputElement, value: string) {
  // 与原生输入一致，Vue 的 v-model 由 input 事件提交值。
  input.value = value
  input.dispatchEvent(new Event('input'))
}

test('插入占位符保留引号和光标；移除重名变量不误删剩余值', async () => {
  const { root, launch, args } = mountLaunch({ args: 'mangohud -windowed', env: [
    { key: 'LANG', value: 'C' }, { key: 'LANG', value: 'zh_CN.UTF-8' },
  ] })
  const tokens = root.querySelector<HTMLDetailsElement>('details')!
  tokens.open = true
  const command = [...tokens.querySelectorAll('button')].find(button => button.textContent === '%command%')!
  // 从未聚焦的文本框没有用户选区，第一次插入应该追加独立参数而不是拼到词尾。
  command.click()
  await nextTick()
  expect(args.value).toBe('mangohud -windowed %command%')

  // 只替换引号内的选区；后面的参数和两侧引号均应原样保留。
  enter(args, 'env "old" -windowed')
  args.setSelectionRange(5, 8)
  const prefix = [...tokens.querySelectorAll('button')].find(button => button.textContent === '${PREFIX}')!
  prefix.click()
  await nextTick()
  expect(args.value).toBe('env "${PREFIX}" -windowed')
  expect(launch.value.args).toBe(args.value)
  expect(args.selectionStart).toBe(14)
  expect(args.selectionEnd).toBe(14)

  // 两个环境变量同名时，只按用户点击的行删除，仍可修正另一行。
  root.querySelector<HTMLButtonElement>('button[aria-label="移除变量 1"]')!.click()
  await nextTick()
  expect(root.querySelector<HTMLInputElement>('input[placeholder="VALUE"]')!.value).toBe('zh_CN.UTF-8')
  expect(launch.value.env).toEqual([{ key: 'LANG', value: 'zh_CN.UTF-8' }])
})

test('桌面命令预览忽略较晚抵达的旧草稿回执', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const old = Promise.withResolvers<{ value: { command: string } }>()
  const preview = vi.fn().mockReturnValueOnce(old.promise).mockResolvedValueOnce({ value: { command: '/games/run --new' } })
  const paths = vi.fn().mockResolvedValue({ value: { executable: '/games/run', cwd: '/games' } })
  vi.stubGlobal('ssmt4Desktop', { gameProfiles: { preview, paths } })
  const { root, args } = mountLaunch({ executable: '/games/run', args: '--old' })
  const output = () => root.querySelector('output')!.textContent!.trim()
  // 打开输出所在的折叠面板后才判断用户能读到的预览状态。
  root.querySelector<HTMLDetailsElement>('details:has(output)')!.open = true

  // 第一次请求已经发出才编辑，确保测试的不是防抖取消，而是在途回执换序。
  await vi.advanceTimersByTimeAsync(200)
  expect(preview).toHaveBeenCalledTimes(1)
  expect(output()).toBe('正在解析启动命令…')
  enter(args, '--new')
  await nextTick()
  await vi.advanceTimersByTimeAsync(200)
  expect(output()).toBe('/games/run --new')

  // 旧回执在新命令已经可见后才完成，最终输出不能回退。
  old.resolve({ value: { command: '/games/run --old' } })
  await old.promise
  await nextTick()
  expect(output()).toBe('/games/run --new')
})
