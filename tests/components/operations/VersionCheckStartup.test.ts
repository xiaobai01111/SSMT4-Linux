import { expect, test, vi } from 'vitest'
import { h, nextTick, ref } from 'vue'
import App from '@/App.vue'
import VersionCheckSettings from '@/components/settings/maintenance/VersionCheckSettings.vue'
import type { ProgramVersions } from '@/desktop/bridge'
import { defaults } from '@/desktop/preferences'
import { usePreferencesStore } from '@/stores/preferences'
import { mountSurface } from '../support/mount'
import { button, notice, readText } from './dom'

type VersionBridge = NonNullable<Window['ssmt4Desktop']>['versionCheck']
type Source = ProgramVersions['sources'][number]
const empty: Source = { name: 'Mirror', release: { status: 'unavailable' } }
const preview: Source = { name: 'Preview', release: { status: 'prerelease_only', tag: 'v1.0.0-alpha' } }
const current: Source = { name: 'Current', release: { status: 'current', tag: 'v1.0.0' } }
const update: Source = { name: 'Official', release: { status: 'update', tag: 'v2.0.0' } }

function reply(sources: Source[], recommendedIndex = 0) {
  // 已安装的版本不带 v，发版标签则使用上游原文。
  return { report: { local: '1.0.0', build: '1.0.0-bace014', configuration: '/data/version.toml', sources, recommendedIndex } }
}

function mountStartup(versionCheck: VersionBridge, enabled = true, includePrereleases = false) {
  return mountSurface({ setup() {
    const ready = ref(false)
    // 和生产启动一样，先恢复宿主偏好再挂载主窗口。
    void usePreferencesStore().update().then(() => { ready.value = true })
    return () => ready.value ? h(App) : null
  } }, { path: '/about', globals: {
    ssmt4Desktop: { versionCheck },
    ssmt4Preferences: { read: async () => ({ ...defaults, checkUpdatesOnStart: enabled, includePrereleases }), previewTitlebarHeight: vi.fn() },
  } })
}

// 保留启动时任一镜像的正式更新通知，同时允许没有正式版时报告原始预发布标签。
test.each([
  { sources: [empty, preview], index: 1, text: '暂无正式版，已有预发布 v1.0.0-alpha', suppressed: '该来源尚未发布任何版本。' },
  { sources: [empty, preview, current, update], index: 3, text: '有新版本', suppressed: '暂无正式版，已有预发布 v1.0.0-alpha' },
])('启动检查通知：$text', async ({ sources, index, text, suppressed }) => {
  const versionCheck = vi.fn<VersionBridge>().mockResolvedValue(reply(sources, index))
  await mountStartup(versionCheck)
  await vi.waitFor(() => expect(notice(text)).toBeDefined())
  expect(notice(suppressed)).toBeUndefined()
  expect(versionCheck.mock.calls).toEqual([['check']])
})

test('启动与手动检测使用同一份正式版推荐，发布页沿用推荐来源序号', async () => {
  // 读取配置没有推荐结果。首个镜像仍然报告当前版本，另一来源已有正式更新。
  const checked = reply([current, update], 1)
  const versionCheck = vi.fn<VersionBridge>().mockResolvedValueOnce(checked)
    .mockResolvedValueOnce({ report: { ...checked.report, sources: [{ name: 'Current' }], recommendedIndex: undefined } })
    .mockResolvedValueOnce(checked).mockResolvedValueOnce({ opened: true })
  await mountStartup(versionCheck)
  await vi.waitFor(() => expect(notice('有新版本')).toBeDefined())
  // 手动检测挂载真实的设置面板，版本以面板数值为准，避免误用上一次启动通知。
  const { root } = await mountSurface(VersionCheckSettings, { globals: { ssmt4Desktop: { versionCheck } } })
  await vi.waitFor(() => expect(button(root, '检测版本').disabled).toBe(false))
  button(root, '检测版本').click()
  await vi.waitFor(() => expect(readText(root, '.stat-value')).toEqual(['1.0.0', 'v2.0.0']))
  expect(notice('已是最新版本')).toBeUndefined()
  button(root, '前往发布页更新').click()
  await vi.waitFor(() => expect(versionCheck.mock.calls).toEqual([['check'], ['read'], ['check'], ['open', 1]]))
})

test('启动检测使用保存的开发版选项，通知标明预发布标签', async () => {
  // 即使首个镜像已经是当前版本，也要提示另一来源中用户明确订阅的更新。
  const versionCheck = vi.fn<VersionBridge>().mockResolvedValue(reply([current,
    { name: 'Official', release: { status: 'update', tag: 'v1.1.0-beta.2', prerelease: true } }], 1))
  await mountStartup(versionCheck, true, true)
  await vi.waitFor(() => expect(notice('有新的开发版：v1.1.0-beta.2')).toBeDefined())
  expect(versionCheck.mock.calls).toEqual([['check-preview']])
})

test('启动检查遇到当前正式版时不通知，即使前面的镜像无发布或只有预发布', async () => {
  const result = Promise.withResolvers<{ report: ProgramVersions }>()
  const versionCheck = vi.fn<VersionBridge>().mockReturnValue(result.promise)
  await mountStartup(versionCheck)
  await vi.waitFor(() => expect(versionCheck).toHaveBeenCalledWith('check'))
  // 等已经发出的检测真正结束，不能在上游回执前断言没有通知。
  result.resolve(reply([empty, preview, current], 2))
  await result.promise
  await nextTick()
  expect(notice('版本检测')).toBeUndefined()
})

test.each([{ error: 'HTTP 404', operationId: '4-2-a' }, { error: 'HTTP 404 [诊断 4-2-a]' }])(
  '启动检查失败保留诊断号，重试后可确认来源无发布 $error', async release => {
  const versionCheck = vi.fn<VersionBridge>()
    .mockResolvedValueOnce(reply([{ name: 'Official', release }]))
    .mockResolvedValueOnce(reply([empty]))
  await mountStartup(versionCheck)
  const failure = '程序版本操作失败。 [诊断 4-2-a]'
  await vi.waitFor(() => expect(notice(failure)).toBeDefined())
  // HTTP 404 仍可能是访问失败，只有重试拿到确认结果才报告没有发布。
  expect(notice('该来源尚未发布任何版本。')).toBeUndefined()
  button(notice(failure)!, '重试').click()
  await vi.waitFor(() => expect(notice('该来源尚未发布任何版本。')).toBeDefined())
  // 成功重试后关闭旧通知，不留下可再次提交的错误操作。
  await vi.waitFor(() => expect(notice(failure)).toBeUndefined())
  expect(versionCheck.mock.calls).toEqual([['check'], ['check']])
})

test('已关闭启动检查时，应用挂载后也不探测发布源', async () => {
  const versionCheck = vi.fn<VersionBridge>()
  const { root } = await mountStartup(versionCheck, false, true)
  // 等主窗口完成挂载，避免把偏好读取中的空页面误认为跳过检测。
  await vi.waitFor(() => expect(root.querySelector('nav')).not.toBeNull())
  expect(versionCheck).not.toHaveBeenCalled()
})
