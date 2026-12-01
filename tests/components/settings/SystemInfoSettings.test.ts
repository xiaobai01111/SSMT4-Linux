import { expect, test, vi } from 'vitest'
import SystemInfoSettings from '@/components/settings/system/SystemInfoSettings.vue'
import type { AdapterInfo, SystemInfo } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, failure, notice, t } from './fixtures'

// 即使原生和图形探测都不可用，固定的主机快照仍包含内核、架构和内存。
const base: SystemInfo = { cpu: null, memory: 16 * 2 ** 30, arch: 'x64', kernel: '6.14-test',
  selection: [], packaging: null, gl: null, native: null }
const blank: AdapterInfo = { name: 'Software Renderer', kind: 'cpu', pci: null, kernelDriver: null,
  kernelVersion: null, driver: null, driverVersion: null, provider: null, api: null }
// 芯片名与商品名有独立展示层级，保留驱动和 PCI 标识便于查找。
const discrete: AdapterInfo = { ...blank, name: 'NAVI31 [Radeon RX 7900]', kind: 'discrete', pci: '0000:03:00.0',
  kernelDriver: 'amdgpu', kernelVersion: '6.14', driver: 'RADV', driverVersion: '25.1', provider: 'Mesa', api: '1.3.300' }
const gl = { version: '4.6 (Core Profile) Mesa 25.1', renderer: 'RADV Renderer', vendor: 'AMD', via: 'glxinfo' }

// 系统探测既可能整次失败，也可能仅某个图形接口没有回执。
async function mountSystem(systemInfo: () => Promise<SystemInfo | null>, rendererSandboxed = true) {
  const { root } = await mountSurface(SystemInfoSettings, { globals: { ssmt4Desktop: { systemInfo, rendererSandboxed } } })
  return { root, refresh: button(root, 'settings.system.refresh') }
}

test('等待探测时禁用刷新，返回后分别展示主机、驱动、ABI 和显卡', async () => {
  // 人工延迟只放在 IPC 边界，加载指示和互斥由真实组件决定。
  const waiting = Promise.withResolvers<SystemInfo>()
  const systemInfo = vi.fn().mockReturnValue(waiting.promise)
  const { root, refresh } = await mountSystem(systemInfo)
  expect(root.querySelector('[role="status"]')?.textContent).toContain(t('settings.system.checking'))
  expect(refresh.disabled).toBe(true)
  refresh.click()
  expect(systemInfo).toHaveBeenCalledTimes(1)
  // 各 ABI 状态故意不同，防止把 64 位 Loader 版本错误复用于 32 位。
  waiting.resolve({ ...base, cpu: 'Sample(R) CPU(TM)', packaging: 'Flatpak', gl,
    native: { distribution: 'Fixture Linux', display: 'Wayland', vulkan: '1.4.300', vulkan32: 'unavailable', vulkan64: 'available',
      gpus: [discrete, { ...blank, pci: discrete.pci }] } })
  await vi.waitFor(() => expect(refresh.disabled).toBe(false))
  expect(root.querySelector('[role="status"]')).toBeNull()
  // CPU 商标标记应剥离；内存从宿主字节数统一换算为 GiB。
  const host = root.querySelector('[aria-labelledby="system-host"]')!
  for (const text of ['Sample CPU', '16.0 GiB', base.kernel, 'Fixture Linux', 'Wayland', 'Flatpak', t('settings.system.sandboxEnabled')]) {
    expect(host.textContent).toContain(text)
  }
  // GL_VERSION 的 API 和驱动不是同一个字段，厂商单独通过探测给出。
  const graphics = root.querySelector('[aria-labelledby="system-graphics"]')!
  expect(graphics.querySelector('.version')?.textContent).toBe('4.6 Core Profile')
  expect(graphics.textContent).toContain('Mesa 25.1')
  expect(graphics.textContent).toContain('RADV Renderer · AMD')
  expect(graphics.textContent).toContain('1.4.300')
  expect(graphics.querySelector('.abi-list .badge-warning')?.textContent).toBe('32 位 不可用')
  expect(graphics.querySelector('.abi-list .badge-success')?.textContent).toBe('64 位 可用')
  expect(graphics.textContent).toContain(discrete.api)

  // 同一个 PCI 插槽可以有多条 ICD 记录；不应让后者覆盖前者。
  const adapters = root.querySelectorAll('.adapter')
  expect([...adapters].map(el => el.querySelector('h4')?.textContent)).toEqual(['Radeon RX 7900', blank.name])
  expect(adapters[0]?.textContent).toContain('NAVI31')
  expect(adapters[0]?.textContent).toContain('RADV · 25.1')
  expect(adapters[0]?.textContent).toContain('amdgpu')
  expect(adapters[1]?.textContent).toContain(t('settings.system.gpuSoftware'))
  expect(adapters[1]?.textContent).toContain(t('settings.system.noDriverDetails'))
})

test('部分探测失败仍显示宿主结果，完整刷新失败保留上一份快照', async () => {
  const partial = { ...base, probeErrors: { native: failure('原生探测不可用'), gl: failure('显示会话不可用') } }
  const fallback = { ...base, kernel: '6.15-recovered', gl: { ...gl, version: '3.1 implementation detail', renderer: 'AMD renderer' } }
  const systemInfo = vi.fn().mockResolvedValueOnce(partial).mockRejectedValueOnce(failure('桥断开')).mockResolvedValueOnce(fallback)
  const { root, refresh } = await mountSystem(systemInfo, false)
  // 两类失败都要可见，但任一失败不能导致整个系统状态丢失。
  const alert = await notice(t('settings.system.apiCheckFailed', { api: 'Vulkan' }))
  expect(alert.textContent).toContain(t('settings.system.apiCheckFailed', { api: 'OpenGL' }))
  expect(root.textContent).toContain(t('settings.system.noDevices'))
  expect(root.textContent).toContain(t('settings.system.noPackaging'))
  expect(root.textContent).toContain(t('settings.system.sandboxDisabled'))
  // 未验证的 ABI 不等于驱动不可用，必须保留两个独立的未知状态。
  const abis = [...root.querySelectorAll('.abi-list .badge-ghost')].map(el => el.textContent)
  expect(abis).toEqual(['32 位 未验证', '64 位 未验证'])
  refresh.click()
  // 刷新被拒绝时旧数据带明确提示，避免把旧快照误当成这次结果。
  const retry = await notice(t('settings.system.previousResults'))
  expect(root.textContent).toContain(base.kernel)
  expect(retry.textContent).not.toContain('桥断开')
  button(retry, 'settings.system.refresh').click()
  await vi.waitFor(() => expect(root.textContent).toContain(fallback.kernel))
  expect(root.textContent).not.toContain(base.kernel)
  expect(root.textContent).toContain(fallback.gl.version)
  // 非拆分格式原样保留；渲染器名称已有厂商时不再重复添加。
  expect(root.textContent).not.toContain('AMD renderer · AMD')
})

test('空回执不能伪造检测结果；重试后可显示单个设备和缺失的 API', async () => {
  const result = { ...base, native: { distribution: null, display: null, vulkan: null,
    vulkan32: 'unknown', vulkan64: 'unknown', gpus: [blank] } } satisfies SystemInfo
  const systemInfo = vi.fn().mockResolvedValueOnce(null).mockResolvedValueOnce(result)
  const { root } = await mountSystem(systemInfo)
  // 初次空回执既不是“无显卡”也不是一份可保留的历史快照。
  const alert = await notice(t('settings.system.checkFailed'))
  expect(root.querySelector('#system-host')).toBeNull()
  expect(alert.textContent).not.toContain(t('settings.system.previousResults'))
  button(alert, 'settings.system.refresh').click()
  await vi.waitFor(() => expect(root.querySelector('.adapter')?.textContent).toContain(blank.name))
  // 缺少 Vulkan API 的设备仍应计数；卡片不补造 PCI 和驱动条目。
  expect(root.querySelector('#system-devices small')?.textContent).toBe(t('settings.system.deviceCountOne', { count: 1 }))
  expect(root.querySelector('.adapter header small')).toBeNull()
  expect(root.querySelector('.adapter dl')).toBeNull()
  expect(root.textContent).not.toContain(t('settings.system.noDevices'))
})

test('无桌面桥时只显示说明，不进入加载或提供重新检测', async () => {
  // 页面支持网页预览，此分支不应调用任何系统探测。
  const { root } = await mountSurface(SystemInfoSettings, { globals: { ssmt4Desktop: undefined } })
  await notice(t('settings.system.desktopOnly'))
  expect(root.querySelector('button')).toBeNull()
  expect(root.querySelector('[role="status"]')).toBeNull()
})
