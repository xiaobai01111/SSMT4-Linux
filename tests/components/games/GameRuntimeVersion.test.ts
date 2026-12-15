import { expect, onTestFinished, test, vi } from 'vitest'
import { h, ref } from 'vue'
import GameRuntimeVersion from '../../../src/components/games/profile/GameRuntimeVersion.vue'
import type { DownloadJob, LocalProton, ProtonReply, ProtonLibrary } from '../../../src/desktop/bridge'
import { useVersionJobsStore } from '../../../src/stores/downloads/versionJobs'
import { mountSurface } from '../support/mount'
import { button, enter, notice, t } from './fixtures'

const managed: LocalProton = {
  id: 'ge.11.42', version: 'GE-Proton-11', path: '/new-library/GE-Proton-11',
  source: 'fixture', family: 'GE', familyId: 'ge', arch: 'x86_64', packageType: 'binary', managed: true,
}

async function mountVersion(local?: () => Promise<ProtonReply<ProtonLibrary>>, model = 'local:old', list?: (scope: string) => Promise<unknown>) {
  const mode = ref(model)
  const surface = await mountSurface({ render: () => h(GameRuntimeVersion, {
    kind: 'proton', label: 'Proton', modelValue: mode.value, 'onUpdate:modelValue': (value: string) => { mode.value = value },
  }) }, { globals: { ssmt4Desktop: local ? { versions: { local }, downloads: list && { list } } : undefined } })
  return { ...surface, mode, select: surface.root.querySelector('select')! }
}

test('读取真实本地选项，保留缺失的选择并区分受管与外部版本', async () => {
  // ID 识别受管版本，对同名外部版本只能保存它的规范路径。
  const external = { ...managed, path: '/steam/Other Proton', managed: false }
  const local = vi.fn<() => Promise<ProtonReply<ProtonLibrary>>>().mockResolvedValue({ value: {
    directory: '/new-library', warnings: [], versions: [managed, external,
      { ...managed, id: 'lost', missing: true }, { ...managed, id: 'source', packageType: 'source' }],
  } })
  // 下载历史首屏由宿主提供，测试不直接改 Pinia 的完成计数。
  const completed: DownloadJob = { kind: 'proton', jobId: '41', releaseId: managed.id, name: managed.version,
    phase: 'complete', received: 100, total: 100, bytesPerSecond: 0, etaSeconds: null, processedEntries: null, error: null }
  let settled = false
  const list = async (scope: string) => ({ value: {
    items: settled && scope === 'history' ? [completed] : [], nextCursor: null, historyRevision: '1',
  } })
  const { root, select, mode, pinia } = await mountVersion(local, 'local:old', list)
  await vi.waitFor(() => expect(select.querySelectorAll('optgroup option')).toHaveLength(2))
  // 丢失目录和旧的源码包都不能作为实际运行时选择。
  // 失效选项仍显示在原处，不会悄悄切回默认值。
  expect(select.selectedOptions[0]?.disabled).toBe(true)
  expect(select.value).toBe('local:old')
  expect([...select.querySelectorAll('optgroup option')].map(el => el.value)).toEqual(['local:ge.11.42', 'path:/steam/Other Proton'])
  expect(root.querySelector('a')?.getAttribute('href')).toBe('/settings?section=proton')
  await enter(select, 'path:/steam/Other Proton')
  expect(mode.value).toBe('path:/steam/Other Proton')

  // 宿主历史出现已结算的安装后，真实下载账本应唤醒选择器重扫。
  const jobs = useVersionJobsStore(pinia)
  jobs.restore()
  onTestFinished(() => jobs.stop())
  await vi.waitFor(() => expect(jobs.loading).toBe(false))
  local.mockResolvedValue({ value: { directory: '/new-library', warnings: [], versions: [managed] } })
  settled = true
  await jobs.refresh()
  await vi.waitFor(() => expect(select.selectedOptions[0]?.disabled).toBe(true))
  expect(mode.value).toBe('path:/steam/Other Proton')
})

test('扫描失败可重试；空库提示与浏览器模式不同', async () => {
  const local = vi.fn<() => Promise<ProtonReply<ProtonLibrary>>>()
    .mockResolvedValueOnce({ error: '测试：目录不可读' })
    // 扫描成功只表示能读取目录，不保证有任一可选择的版本。
    .mockResolvedValue({ value: { directory: '/library', warnings: [], versions: [] } })
  const { root, select } = await mountVersion(local, 'default')
  const error = await notice('测试：目录不可读')
  button(error, 'game.common.retry').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.runtime.noLocalVersions')))
  expect(select.value).toBe('default')
  expect(local).toHaveBeenCalledTimes(2)
})

test('浏览器仍提供预设，但不显示本地管理入口', async () => {
  // 网页仍能编辑可导出的预设，不可访问的本地版本不应阻止编辑。
  const { root, select, mode } = await mountVersion(undefined, 'default')
  expect(root.textContent).toContain(t('game.runtime.desktopLocalVersions'))
  expect(root.querySelector('a')).toBeNull()
  await enter(select, 'ge')
  expect(mode.value).toBe('ge')
})

test('桌面可回读旧发行偏好，重新选择时固定安装身份', async () => {
  const local = async () => ({ value: { directory: '/library', warnings: [], versions: [managed] } })
  const { select, mode } = await mountVersion(local, 'experimental')
  await vi.waitFor(() => expect(select.querySelectorAll('optgroup option')).toHaveLength(1))
  expect(select.value).toBe('experimental')
  // 在用户明确选择之前，已有档案不会随本机版本列表的加载而变化。
  expect(mode.value).toBe('experimental')
  await enter(select, 'local:' + managed.id)
  expect(mode.value).toBe('local:' + managed.id)
  expect([...select.options].map(option => option.value)).toEqual(['default', 'custom', 'local:' + managed.id])
})
