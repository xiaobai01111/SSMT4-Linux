import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import ResourceCheckSettings from '@/components/settings/maintenance/ResourceCheckSettings.vue'
import ResourceLossNotice from '@/components/settings/maintenance/ResourceLossNotice.vue'
import type { ResourceCheck } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, notice } from './dom'

type ResourceBridge = NonNullable<Window['ssmt4Desktop']>['resourceCheck']
// 路径是宿主检测的目录，不是资源文件在测试中的真实存储位置。
const missing: ResourceCheck = { missing: true, directory: '/lost-mount/resource',
  sources: [{ id: 'official', name: 'Official' }], configuration: '/data/sources.toml', preview: null }

test('恢复前只提供核对目录和全量拉取，收到恢复回执才重新显示资源清单', async () => {
  const rechecked = Promise.withResolvers<ResourceCheck>()
  const restore = Promise.withResolvers<ResourceCheck>()
  const resourceCheck = vi.fn<ResourceBridge>().mockResolvedValueOnce(missing)
    .mockReturnValueOnce(rechecked.promise).mockReturnValueOnce(restore.promise)
  const { root } = await mountSurface(ResourceCheckSettings, { globals: { ssmt4Desktop: { resourceCheck } } })
  await vi.waitFor(() => expect(root.querySelector('code bdi')?.textContent).toBe(missing.directory))
  // 目录报告为丢失时，旧清单不能被视为仍可用。
  expect(root.querySelector('table')).toBeNull()

  // 重查只读目录；未恢复时不能用普通增量检测代替全量拉取。
  button(root, '重新检查目录').click()
  await nextTick()
  expect(button(root, '正在读取…').disabled).toBe(true)
  expect(button(root, '全量拉取资源').disabled).toBe(true)
  expect(resourceCheck.mock.calls).toEqual([['read'], ['read']])
  // 等待重查回执重新启用按钮，不能在 Vue 更新禁用状态前就开始恢复。
  rechecked.resolve(missing)
  await vi.waitFor(() => expect(button(root, '全量拉取资源').disabled).toBe(false))
  button(root, '全量拉取资源').click()
  // 恢复进行中同时禁用两条路径，避免绕过单操作约束。
  await nextTick()
  expect(button(root, '正在全量拉取资源…').disabled).toBe(true)
  expect(button(root, '重新检查目录').disabled).toBe(true)
  expect(resourceCheck).toHaveBeenLastCalledWith('restore', 'official')
  expect(root.querySelector('table')).toBeNull()
  // 清单仅随确认完成的回执恢复，而不是点击时抢先渲染。
  restore.resolve({ ...missing, missing: false, changed: true, local: { resource: '1.0.0' } })
  await vi.waitFor(() => expect(root.querySelector('.index-entry dd')?.textContent).toBe('1.0.0'))
  expect(root.querySelector('details')).toBeNull()
  expect(root.querySelector('code')).toBeNull()
  expect(button(root, '检测资源').disabled).toBe(false)
})

test('读取失败可在窗口通知中重试，无资源来源时不能启动恢复', async () => {
  const resourceCheck = vi.fn<ResourceBridge>().mockResolvedValueOnce({ ...missing, missing: false,
    errorCode: 'RESOURCE_OPERATION_FAILED', error: 'configuration read failed', operationId: 'b-1-2' })
    .mockResolvedValueOnce({ ...missing, sources: [] })
  const { root } = await mountSurface(ResourceCheckSettings, { globals: { ssmt4Desktop: { resourceCheck } } })
  const text = '资源操作失败。 [诊断 b-1-2]'
  await vi.waitFor(() => expect(notice(text)).toBeDefined())
  // 读取失败的重试来自通知入口，不能转换为主动检查。
  button(notice(text)!, '重试').click()
  await vi.waitFor(() => expect(root.querySelector('code bdi')?.textContent).toBe(missing.directory))
  // 恢复按钮依赖有效来源，不能拿错误回执里的旧列表直接发起拉取。
  expect(button(root, '全量拉取资源').disabled).toBe(true)
  expect(resourceCheck.mock.calls).toEqual([['read'], ['read']])
  await vi.waitFor(() => expect(notice(text)).toBeUndefined())
})

test('没有可回填的目录时仍提供修复入口，稍后处理关闭失败提示', async () => {
  const { root, router } = await mountSurface(ResourceLossNotice, {
    path: '/about', props: { directory: '', failure: '无法确认资源目录状态。' },
  })
  const dialog = root.querySelector('dialog')!
  expect(dialog.open).toBe(true)
  expect(dialog.querySelector('code')).toBeNull()
  expect(dialog.querySelector('a')?.getAttribute('href')).toBe('/settings?section=resource-check')
  await vi.waitFor(() => expect(notice('无法确认资源目录状态。')).toBeDefined())

  // 稍后处理仅关闭对话框和本次提示，不改变当前页面。
  button(dialog, '稍后处理').click()
  expect(dialog.open).toBe(false)
  expect(router.currentRoute.value.fullPath).toBe('/about')
  await vi.waitFor(() => expect(notice('无法确认资源目录状态。')).toBeUndefined())
})

test('网页资源检测只显示桌面提示，不展示操作按钮', async () => {
  const { root } = await mountSurface(ResourceCheckSettings)
  // 浏览器没有宿主桥，不能留下表面可点击但无效果的按钮。
  expect(root.querySelector('button')).toBeNull()
  expect(notice('请在桌面应用中使用运维功能。')).toBeDefined()
})
