import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import RuntimeStep from '@/components/onboarding/RuntimeStep.vue'
import type { DownloadJob, LocalProton, ProtonFamily, ProtonLibrary, ResourceCheck, SystemDependencies } from '@/desktop/bridge'
import { translate } from '../../../src/shared/translate.ts'
import { button } from '../operations/dom'
import { mountSurface } from '../support/mount'

type Desktop = NonNullable<Window['ssmt4Desktop']>
const text = (key: string) => translate('zh-CN', key)
const click = (root: HTMLElement, key: string) => button(root, text(key)).click()
// 显示名称用于界面，传给恢复动作的是宿主来源标识。
const source = { id: 'origin', name: 'Resources' }
const ready: ResourceCheck = { sources: [source], configuration: '/resources.toml', preview: null, local: { resource: '3' } }
const release = { id: 'ge.1.2', version: 'GE-Proton', source: 'GE', published: '2026-08-15', arch: 'x86_64', size: 2048 }
const family: ProtonFamily = { id: 'ge', name: 'GE', installable: true, error: null, versions: [release], releaseActions: { [release.id]: 'install' } }
const installed: LocalProton = { ...release, path: '/proton/GE-Proton', family: 'GE', familyId: 'ge', packageType: 'binary', managed: true }
// 观察时仍用宿主原始任务号，不转换成可能丢失精度的 JS 数字。
const queued: DownloadJob = { jobId: '9223372036854775760', kind: 'proton', releaseId: release.id, name: release.version,
  phase: 'queued', received: 0, total: release.size, bytesPerSecond: 0, etaSeconds: null, processedEntries: null, error: null }
const library = (...versions: LocalProton[]): ProtonLibrary => ({ directory: '/proton', versions, warnings: [],
  releaseActions: versions.length ? { [release.id]: 'installed' } : {} })

async function mountRuntime(umu: SystemDependencies['umu']) {
  // 本机环境与远程目录独立注入，以记录用户授权之前实际访问了哪个桥接方法。
  const onReport = vi.fn()
  const proton = {
    local: vi.fn<Desktop['versions']['local']>().mockResolvedValue({ value: library() }),
    remote: vi.fn<Desktop['versions']['remote']>().mockResolvedValue({ value: [family] }),
    importInstalled: vi.fn<Desktop['versions']['importInstalled']>().mockResolvedValue({ value: null }),
  }
  const downloads = { list: vi.fn(), resume: vi.fn(), enqueue: vi.fn().mockResolvedValue({ value: queued }), get: vi.fn() }
  // list 只用于监视误触全局订阅；该步骤的正常路径只查询一个任务。
  const resourceCheck = vi.fn<Desktop['resourceCheck']>().mockResolvedValue(ready)
  const systemDependencies = vi.fn<Desktop['systemDependencies']>().mockResolvedValue({ umu })
  const { root } = await mountSurface(RuntimeStep, { props: { onReport },
    globals: { ssmt4Desktop: { versions: proton, downloads, resourceCheck, systemDependencies } } })
  return { root, onReport, proton, downloads, resourceCheck }
}

test('选择稍后配置只更改报告状态，不检查在线来源或提交下载', async () => {
  const { root, onReport, proton, downloads, resourceCheck } = await mountRuntime('present')
  // 包存在但入口未证实，仍应和缺少的 Proton 一起计入未就绪组件。
  await vi.waitFor(() => expect(onReport).toHaveBeenLastCalledWith({ state: 'incomplete', warnings: 2 }))
  expect(root.textContent).toContain(text('onboarding.runtime.umuInstall'))
  click(root, 'onboarding.runtime.later')
  await nextTick()
  expect(onReport).toHaveBeenLastCalledWith({ state: 'deferred', warnings: 2 })
  expect(resourceCheck).toHaveBeenCalledExactlyOnceWith('read')
  expect(proton.remote).not.toHaveBeenCalled()
  expect(downloads.enqueue).not.toHaveBeenCalled()
  expect(downloads.list).not.toHaveBeenCalled()
  expect(downloads.get).not.toHaveBeenCalled()
})

test('在线目录不自动入队；只追踪用户所选任务并复核本地安装', async () => {
  const { root, onReport, proton, downloads } = await mountRuntime('available')
  await vi.waitFor(() => expect(onReport).toHaveBeenLastCalledWith({ state: 'incomplete', warnings: 1 }))
  click(root, 'onboarding.runtime.protonCheckOnline')
  await vi.waitFor(() => expect(root.querySelector('#runtime-release')).not.toBeNull())
  const install = button(root, text('onboarding.runtime.protonDownload'))
  // 清单出现和选择版本都不视作已授权下载。
  expect(proton.remote).toHaveBeenCalledExactlyOnceWith('proton', true)
  expect(install.disabled).toBe(true)
  expect(downloads.enqueue).not.toHaveBeenCalled()
  const select = root.querySelector<HTMLSelectElement>('#runtime-release')!
  select.value = release.id
  select.dispatchEvent(new Event('change', { bubbles: true }))
  await nextTick()
  // 选择器必须回显有效附件，但改变选择本身不能代替点击下载。
  expect(downloads.enqueue).not.toHaveBeenCalled()

  // 任务结算只触发本地目录再扫，直到宿主确认版本才报告就绪。
  proton.local.mockResolvedValueOnce({ value: library(installed) })
  // 首次返回已暂停的任务。引导页仅在宿主发布继续操作后允许用户提交。
  downloads.enqueue.mockResolvedValueOnce({ value: { ...queued, phase: 'paused', actions: ['resume'] } })
  downloads.resume.mockResolvedValueOnce({ value: queued })
  downloads.get.mockResolvedValueOnce({ value: { ...queued, phase: 'complete' } })
  install.click()
  await vi.waitFor(() => expect(button(root, text('download.action.resume')).disabled).toBe(false))
  expect(downloads.resume).not.toHaveBeenCalled()
  click(root, 'download.action.resume')
  expect(downloads.resume).toHaveBeenCalledExactlyOnceWith(queued.jobId)
  await vi.waitFor(() => expect(onReport).toHaveBeenLastCalledWith({ state: 'ready', warnings: 0 }), { timeout: 3_000 })
  expect(proton.local).toHaveBeenCalledTimes(2)
  expect(downloads.enqueue).toHaveBeenCalledExactlyOnceWith('proton', release.id)
  expect(downloads.get).toHaveBeenCalledExactlyOnceWith(queued.jobId)
  expect(downloads.list).not.toHaveBeenCalled()
})

test('缺失的基础资源只在明确选择恢复后交给宿主下载', async () => {
  const { root, onReport, resourceCheck } = await mountRuntime('available')
  await vi.waitFor(() => expect(onReport).toHaveBeenLastCalledWith({ state: 'incomplete', warnings: 1 }))
  // 模拟外接目录离线；先重新读本地状态，再显示服务器恢复入口。
  resourceCheck.mockResolvedValueOnce({ ...ready, missing: true, directory: '/resources' }).mockResolvedValueOnce(ready)
  click(root, 'onboarding.runtime.localCheck')
  await vi.waitFor(() => expect(onReport).toHaveBeenLastCalledWith({ state: 'incomplete', warnings: 2 }))
  expect(resourceCheck.mock.calls).toEqual([['read'], ['read']])
  click(root, 'resource.restore')
  await vi.waitFor(() => expect(onReport).toHaveBeenLastCalledWith({ state: 'incomplete', warnings: 1 }))
  expect(resourceCheck.mock.calls).toEqual([['read'], ['read'], ['restore', source.id]])
})

test('取消导入不改变报告，成功登记后重新扫描 Proton', async () => {
  const { root, onReport, proton, downloads } = await mountRuntime('available')
  await vi.waitFor(() => expect(onReport).toHaveBeenLastCalledWith({ state: 'incomplete', warnings: 1 }))
  const importButton = button(root, text('proton.manager.import'))
  const cancelled = Promise.withResolvers<{ value: null }>()
  proton.importInstalled.mockReturnValueOnce(cancelled.promise)
  importButton.click()
  // 先等原生选择器进入等待，再释放取消；避免同一渲染周期读取到旧的按钮状态。
  await nextTick()
  expect(importButton.disabled).toBe(true)
  cancelled.resolve({ value: null })
  await vi.waitFor(() => expect(importButton.disabled).toBe(false))
  expect(proton.local).toHaveBeenCalledTimes(1)

  proton.local.mockResolvedValueOnce({ value: library(installed) })
  proton.importInstalled.mockResolvedValueOnce({ value: { path: installed.path, added: true } })
  importButton.click()
  expect(proton.importInstalled).toHaveBeenCalledTimes(2)
  await vi.waitFor(() => expect(onReport).toHaveBeenLastCalledWith({ state: 'ready', warnings: 0 }))
  expect(proton.local).toHaveBeenCalledTimes(2)
  expect(downloads.enqueue).not.toHaveBeenCalled()
})
