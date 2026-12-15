import { expect, test, vi } from 'vitest'
import { h, reactive } from 'vue'
import GameRuntimeSettings from '../../../src/components/games/profile/GameRuntimeSettings.vue'
import { runtimeDefaults } from '../../../src/features/games/runtime'
import { mountSurface } from '../support/mount'
import { enter, field, notice, t } from './fixtures'

async function mountRuntime(picker = vi.fn().mockResolvedValue({ status: 'selected', path: '/runtime/test proton' })) {
  const runtime = reactive(runtimeDefaults())
  const write = vi.fn<NonNullable<Window['ssmt4Logging']>['write']>().mockResolvedValue(undefined)
  // 旧配置中的非预设 HUD 值必须保留，不能在打开编辑器时被默认项吞掉。
  runtime.dxvk.hud = 'devinfo,memory'
  // 共享父级草稿与真实表单，避免只验证下拉框显示而漏掉保存值。
  const { root } = await mountSurface({ render: () => h(GameRuntimeSettings, { modelValue: runtime }) }, {
    globals: { ssmt4Desktop: { chooseGamePath: picker }, ssmt4Logging: { write } },
  })
  return { root, runtime, picker, write }
}

function select(root: ParentNode, key: string) {
  return field<HTMLSelectElement>(root, key)
}

function input(root: ParentNode, key: string) {
  return field<HTMLInputElement>(root, key)
}

test('原生模式禁用兼容设置，返回 Proton 时保留自选版本和目录', async () => {
  const { root, runtime, picker } = await mountRuntime()
  // Steam 应用号按文本保存，绝对路径中的空格也不能被裁切。
  await enter(input(root, 'game.runtime.steamAppId'), '480')
  await enter(select(root, 'game.runtime.selectProton'), 'custom')
  const path = input(root, 'game.runtime.protonDirectory')
  path.parentElement!.querySelector('button')!.click()
  await vi.waitFor(() => expect(path.value).toBe('/runtime/test proton'))
  expect(picker).toHaveBeenCalledWith('directory')
  expect(runtime).toMatchObject({ steamAppId: '480', proton: { version: 'custom', directory: path.value } })

  // 隐藏版本选择并锁住高级控件，但不要抹掉之前编辑的兼容参数。
  await enter(select(root, 'game.runtime.mode'), 'native')
  expect(root.textContent).toContain(t('game.runtime.nativeHint'))
  expect(root.querySelector<HTMLFieldSetElement>('.advanced-runtime')?.disabled).toBe(true)
  expect(root.textContent).not.toContain(t('game.runtime.selectProton'))
  await enter(select(root, 'game.runtime.mode'), 'proton')
  expect(select(root, 'game.runtime.selectProton').value).toBe('custom')
  expect(input(root, 'game.runtime.protonDirectory').value).toBe('/runtime/test proton')
})

test('WineD3D 和关闭 D3D12 分别隐藏不适用的图形选项', async () => {
  const { root, runtime } = await mountRuntime()
  // 自动管理依赖组件仍处于自动版本，启用结果分别归属各自字段。
  input(root, 'game.runtime.autoDxvk').click()
  input(root, 'game.runtime.autoVkd3d').click()
  expect(runtime).toMatchObject({ installDxvk: true, installVkd3d: true })
  // Direct3D 12 的配置需要保留底层枚举值，不能使用已翻译的标签。
  await enter(select(root, 'game.runtime.debugLevel'), 'trace')
  await enter(select(root, 'DXR'), 'on')
  await enter(select(root, 'game.runtime.d3dFeatureLevel'), '12_2')
  input(root, 'game.runtime.forceDx12').click()
  await enter(input(root, 'VKD3D_CONFIG'), 'single_queue')
  expect(runtime.vkd3d).toMatchObject({ config: 'single_queue', debug: 'trace', dxr: 'on', featureLevel: '12_2', forceDx12: true })

  // 上层开关只屏蔽 VKD3D，DXVK 独立保留；WineD3D 则使两者都不再适用。
  input(root, 'game.runtime.disableD3d12').click()
  await vi.waitFor(() => expect(select(root, 'game.runtime.vkd3dVersion').disabled).toBe(true))
  expect(root.textContent).toContain(t('game.runtime.dxvkAdvanced'))
  expect(root.textContent).not.toContain(t('game.runtime.vkd3dAdvanced'))
  input(root, 'game.runtime.disableD3d12').click()
  await enter(select(root, 'game.runtime.dxvkVersion'), 'disabled')
  expect(select(root, 'game.runtime.vkd3dVersion').disabled).toBe(true)
  expect(root.textContent).toContain(t('game.runtime.wineD3dHint'))
  expect(root.textContent).not.toContain(t('game.runtime.dxvkAdvanced'))
  // 恢复兼容性后仍然能取回之前编辑的调试设置。
  await enter(select(root, 'game.runtime.dxvkVersion'), 'auto')
  expect(select(root, 'game.runtime.debugLevel').value).toBe('trace')
})

test('高级运行时编辑保存字段类型并提示停用容器的影响', async () => {
  const { root, runtime, write } = await mountRuntime()
  const hud = select(root, 'DXVK_HUD')
  expect(hud.selectedOptions[0]?.disabled).toBe(true)
  expect(hud.value).toBe('devinfo,memory')
  await enter(hud, 'version,fps')
  await enter(select(root, 'game.runtime.vsync'), 'off')
  await enter(input(root, 'game.runtime.dxvkConfigFile'), '/runtime/dxvk.conf')
  input(root, 'game.runtime.asyncShaders').click()
  // 游戏限帧和容器刷新率均保存为数值，后者支持小数刷新率。
  const fps = input(root, 'game.runtime.maxFps')
  await enter(fps, '120')
  expect(runtime.dxvk).toMatchObject({ hud: 'version,fps', vsync: 'off', configFile: '/runtime/dxvk.conf', async: true, maxFps: 120 })
  await enter(fps, '')
  // 空数字输入不能把 NaN 写入 JSON，负数也不能污染草稿。
  expect(runtime.dxvk.maxFps).toBe(0)
  const refresh = input(root, 'game.runtime.gamescopeRefresh')
  await enter(refresh, '-5')
  expect(runtime.proton.gamescopeRefresh).toBe(0)
  await enter(refresh, '59.94')
  await enter(select(root, 'game.runtime.windowsVersion'), '11')
  await enter(select(root, 'game.runtime.language'), 'ja')
  await enter(input(root, 'game.runtime.dllOverrides'), 'winmm=n,b')
  await enter(input(root, 'WINEDEBUG'), '+seh')
  await enter(input(root, 'game.runtime.registryFile'), '/runtime/game.reg')
  await enter(input(root, 'game.runtime.gamescopeResolution'), '1920x1080')
  // 高级字段写完再切换容器；告警不应覆盖刚才填写的选项。
  input(root, 'game.runtime.pressureVessel').click()
  await notice(t('game.runtime.hostLibrariesWarning'))
  // 同一告警持续展示时再编辑其他字段，不产生第二条日志。
  await enter(input(root, 'game.runtime.maxFps'), '60')
  expect(write).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    level: 'WARNING', module: 'ui', event: 'game.runtime.hostLibrariesWarning',
    message: t('game.runtime.hostLibrariesWarning'),
  }))
  expect(runtime.proton).toMatchObject({ windows: '11', language: 'ja', dllOverrides: 'winmm=n,b', wineDebug: '+seh',
    registryFile: '/runtime/game.reg', gamescopeResolution: '1920x1080', gamescopeRefresh: 59.94, pressureVessel: false })
})

test('按资源声明锁定设备名称输入时保留用户的筛选值', async () => {
  const { root, runtime } = await mountRuntime()
  const filter = input(root, 'DXVK_FILTER_DEVICE_NAME')
  await enter(filter, 'Internal GPU')
  input(root, 'game.runtime.disableGpuFilter').click()
  await vi.waitFor(() => expect(filter.disabled).toBe(true))
  // 禁用过滤只对执行时生效，用户恢复筛选后应看到之前设置的值。
  expect(runtime.dxvk.gpuFilter).toBe('Internal GPU')
  input(root, 'game.runtime.disableGpuFilter').click()
  await vi.waitFor(() => expect(filter.disabled).toBe(false))
  expect(filter.value).toBe('Internal GPU')
})
