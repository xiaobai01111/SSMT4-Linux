import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { DownloadJob, ProtonReply } from '@/desktop/bridge'
import { button, enter, failure, notice, t } from './fixtures'
import { downloadBridge, family, ge, installed, latest, library, mountVersions, older, protonBridge, summary } from './protonFixtures'

// 任务编号超过 JS 安全整数范围，结算时必须保持原始字符串身份。
const newJob: DownloadJob = { jobId: '9223372036854775760', kind: 'proton', releaseId: latest.id, name: latest.version,
  phase: 'queued', received: 0, total: latest.size, error: null, bytesPerSecond: 0, etaSeconds: null, processedEntries: null }

test('安装按类别与附件去重，任务结算后重新扫描已安装版本', async () => {
  const queued = Promise.withResolvers<ProtonReply<DownloadJob>>()
  // 图形库任务即使附件 ID 相同，也不算作 Proton 安装或阻塞它。
  const other: DownloadJob = { ...newJob, jobId: '30', kind: 'dxvk' }
  const { rows, downloads } = downloadBridge([other])
  downloads.enqueue.mockReturnValue(queued.promise)
  const proton = protonBridge()
  const { root, jobs } = await mountVersions({ versions: proton, downloads })
  await vi.waitFor(() => expect(jobs.active).toHaveLength(1))
  const panel = family(root, ge.name)
  const remote = panel.querySelectorAll('select')[1]!
  // 宿主故意先给旧版本；界面按发布时间排序，而非依赖回执顺序。
  expect([...remote.options].slice(1).map(option => option.value)).toEqual([latest.id, older.id])
  await enter(remote, older.id)
  expect(button(panel, 'proton.family.installed').disabled).toBe(true)
  await enter(remote, latest.id)
  // 新附件的元数据应对应选中项，日期按 UTC 跨到下一天。
  const download = button(panel, 'proton.family.download')
  expect(download.disabled).toBe(false)
  expect(panel.textContent).toContain('2 MiB')
  expect(panel.querySelector('time')?.textContent).toContain('2026-01-02')
  expect(remote.selectedOptions[0]?.textContent).toContain(t('proton.family.prerelease'))

  // 连续点击可先于 DOM 禁用；共享队列仍必须只提交一次。
  download.click()
  download.click()
  await nextTick()
  expect(downloads.enqueue).toHaveBeenCalledExactlyOnceWith('proton', latest.id)
  expect(button(panel, 'proton.family.queued').disabled).toBe(true)
  rows.active = [other, newJob]
  queued.resolve({ value: newJob })
  await vi.waitFor(() => expect(summary(root, t('proton.manager.activeJobs'))).toBe('1'))
  await vi.waitFor(() => expect(jobs.loading).toBe(false))

  // 只有完成回执触发重扫，不能在提交时把版本标成已安装。
  proton.local.mockResolvedValue({ value: library(installed(), installed(latest)) })
  rows.active = [other]
  rows.history = [{ ...newJob, phase: 'complete', received: latest.size }]
  // 模拟回到窗口，生产订阅应立即读取新快照而无需等待定时器。
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(button(panel, 'proton.family.installed').disabled).toBe(true))
  expect(proton.local).toHaveBeenCalledTimes(2)
  expect(proton.remote).toHaveBeenCalledTimes(1)
  expect(summary(root, t('proton.manager.activeJobs'))).toBe('0')
  expect(summary(root, t('proton.manager.installedVersions'))).toBe('2')
  expect(root.querySelector('a[href="/downloads"]')?.textContent).toContain(t('proton.manager.downloads'))
})

test('切换选择撤销卸载确认，宿主拒绝后仍能重试同一受管附件', async () => {
  const proton = protonBridge()
  const owned = installed()
  const missing = { ...installed(latest), missing: true, canRemove: false }
  proton.local.mockResolvedValue({ value: library(owned, missing) })
  // 写锁拒绝用稳定错误代码本地化，原始回执只用于诊断。
  proton.remove.mockResolvedValueOnce({ ...failure('宿主写锁'), errorCode: 'VERSION_LIBRARY_BUSY', errorParams: { kind: 'Proton' } })
  const { root } = await mountVersions({ versions: proton })
  await vi.waitFor(() => expect(root.querySelector('.family-id')?.textContent).toBe(ge.id))
  const panel = family(root, ge.name)
  const local = panel.querySelector('select')!
  const dialog = panel.querySelector('dialog')!
  // 打开确认层本身不应改变本地库。
  await enter(local, owned.path)
  button(panel, 'proton.family.remove').click()
  expect(dialog.open).toBe(true)
  expect(proton.remove).not.toHaveBeenCalled()
  // 目录丢失的收据不再具有可验证的卸载目标；原确认不得作用到新路径。
  await enter(local, missing.path)
  expect(dialog.open).toBe(false)
  expect(button(panel, 'proton.family.remove').disabled).toBe(true)
  expect(local.selectedOptions[0]?.textContent).toContain(t('proton.local.ownershipUnknown'))

  await enter(local, owned.path)
  button(panel, 'proton.family.remove').click()
  button(dialog, 'proton.family.confirmRemove').click()
  await notice(t('proton.manager.busy', { kind: 'Proton' }))
  expect(local.value).toBe(owned.path)
  expect(proton.remove).toHaveBeenCalledExactlyOnceWith('proton', owned.id)
  // 下次确认成功才重扫；已删除的路径应退回占位项而非选择其他版本。
  proton.local.mockResolvedValue({ value: library(missing) })
  button(panel, 'proton.family.remove').click()
  button(dialog, 'proton.family.confirmRemove').click()
  await vi.waitFor(() => expect(local.value).toBe(''))
  expect(proton.remove.mock.calls).toEqual([['proton', owned.id], ['proton', owned.id]])
  expect([...local.options].map(option => option.value)).toEqual(['', missing.path])
})
