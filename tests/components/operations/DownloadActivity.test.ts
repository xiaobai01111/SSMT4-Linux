import { expect, test, vi } from 'vitest'
import App from '@/App.vue'
import type { DownloadJob, DownloadHistoryPage, ProtonReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { downloadsHost, job } from './downloads'
import { readText } from './dom'

// 下载、兼容组件解压和资源包登记各自只有相应阶段能观测的字段。
const transfer = { ...job('40', 'GE-Proton transfer', 'downloading'), received: 4096, total: 8192,
  bytesPerSecond: 2048, diskWriteBytesPerSecond: 1024, etaSeconds: 62 }
const archive: DownloadJob = { ...job('43', 'DXVK archive', 'extracting'), kind: 'dxvk', processedEntries: 7 }
const migration: DownloadJob = { ...job('44', '3DMigoto package', 'publishing'), kind: 'migoto',
  diskWriteBytesPerSecond: 3072, installProgress: { stage: 'indexing', entries: 2, totalEntries: 4,
    bytes: 0, totalBytes: null, elapsedMs: 5100 } }

function rates(scope: ParentNode, name: string) {
  return readText(scope.querySelector(`section[aria-label="${name}"]`)!, 'dd')
}

test('下载中心区分速度、等待队列和不同安装阶段', async () => {
  const active: DownloadJob[] = [transfer, job('41', 'Queued DXVK', 'queued'), archive, migration,
    { ...job('42', 'Paused VKD3D', 'paused'), kind: 'vkd3d', received: 512, error: 'peer disconnected' }]
  const { bridge } = downloadsHost(active)
  const { root } = await mountSurface(App, { path: '/downloads', globals: { ssmt4Desktop: { databaseReady: true, downloads: bridge } } })
  await vi.waitFor(() => expect(root.querySelector('#download-44')).not.toBeNull())

  // 网络量只累加下载任务；正在写盘的资源包即使没有网络速度也必须纳入总量。
  expect(readText(root, '.overview span')).toEqual(['网络速度 2 KiB/s', '磁盘写入速度 4 KiB/s', '排队中 1', '· 已暂停 1'])
  const transferRow = root.querySelector('#download-40')!
  expect(transferRow.textContent).toContain('预计剩余 00:01:02')
  expect(transferRow.textContent).toContain('4 KiB / 8 KiB')
  expect(transferRow.querySelector('progress')?.value).toBe(50)

  // 关闭的取消确认框仍挂载在 DOM 中，但其标题不是队列中的任务名。
  expect(readText(root, '.queue li .summary > h3')).toEqual(['Queued DXVK', 'Paused VKD3D'])

  // 自动暂停保留有效字节与失败原因；未知总量不显示虚构的百分比。
  const paused = root.querySelector('#download-42')!
  expect(paused.textContent).toContain('网络异常，已暂停')
  expect(paused.textContent).toContain('512 B')
  const detail = paused.querySelector('details')!
  detail.querySelector('summary')!.click()
  expect(detail.open).toBe(true)
  expect(detail.querySelector('p')?.textContent).toContain('peer disconnected')
  expect(paused.querySelector('progress')).toBeNull()

  // 普通组件用步骤说明解压阶段，资源包则按登记条目给出进度。
  const component = root.querySelector('#download-43')!
  expect(component.querySelector('[aria-current="step"]')?.textContent?.trim()).toBe('解压文件')
  expect(component.textContent).toContain('已处理 7 项')
  expect(component.querySelector('button')).toBeNull()
  const packageRow = root.querySelector('#download-44')!
  expect(packageRow.textContent).toContain('正在处理资源包，不能取消')
  expect(packageRow.querySelector('ol')).toBeNull()
  expect(packageRow.querySelector('progress')?.value).toBe(50)
  expect(rates(root, migration.name)).toEqual(['—', '3 KiB/s', '—', '3 KiB/s'])
})

test('远程 Mod 在传输中可取消但不可暂停；发布期间不能取消', async () => {
  const remote: DownloadJob = { ...transfer, kind: 'remoteMod', actions: ['cancel'], releaseId: 'wwmi:9:dx12:nexus:1:4' }
  const publishing = { ...remote, jobId: '91', phase: 'publishing', actions: [] } as const
  const { bridge } = downloadsHost([remote, publishing])
  const { root } = await mountSurface(App, { path: '/downloads', globals: { ssmt4Desktop: { databaseReady: true, downloads: bridge } } })
  await vi.waitFor(() => expect(root.querySelector('#download-91')).not.toBeNull())
  const row = root.querySelector('#download-40')!
  expect(readText(row, '.actions button')).toEqual(['取消'])
  expect(root.querySelector('#download-91 button')).toBeNull()
  row.querySelector<HTMLButtonElement>('.actions button')!.click()
  const dialog = row.querySelector('dialog')!
  expect(dialog.open).toBe(true)
  bridge.cancel.mockResolvedValue({ value: { ...remote, phase: 'cancelling' } })
  dialog.querySelector<HTMLButtonElement>('button[type="button"]')!.click()
  await vi.waitFor(() => expect(bridge.cancel).toHaveBeenCalledExactlyOnceWith(remote.jobId))
})

test('轮询只在新快照到达后更新图表峰值，并清除一分钟外的采样', async () => {
  // 图表读单调时钟；控制采样窗口不需要等待真实的一分钟。
  let clock = 100_000
  vi.spyOn(performance, 'now').mockImplementation(() => clock)
  const active: DownloadJob[] = [transfer]
  const { bridge } = downloadsHost(active)
  const next = Promise.withResolvers<ProtonReply<DownloadHistoryPage>>()
  const { root } = await mountSurface(App, { path: '/downloads', globals: { ssmt4Desktop: { databaseReady: true, downloads: bridge } } })
  await vi.waitFor(() => expect(root.querySelector('#download-40')).not.toBeNull())
  // 使用同一个图表节点观察两轮回执，确保不是重挂载造成旧峰值消失。
  const activity = root.querySelector(`section[aria-label="${transfer.name}"]`)!
  expect(rates(root, transfer.name)).toEqual(['2 KiB/s', '1 KiB/s', '2 KiB/s', '1 KiB/s'])

  // 同一秒的第二个宿主快照不能抹掉已观测峰值；在途请求不提前改变当前读数。
  bridge.list.mockReturnValueOnce(next.promise)
  await vi.waitFor(() => expect(bridge.list).toHaveBeenCalledTimes(3), { timeout: 1600 })
  expect(rates(root, transfer.name)[0]).toBe('2 KiB/s')
  active[0] = { ...transfer, bytesPerSecond: 512, diskWriteBytesPerSecond: 4096 }
  next.resolve({ value: { items: active, nextCursor: null, historyRevision: '1' } })
  await vi.waitFor(() => expect(rates(root, transfer.name)).toEqual(['512 B/s', '4 KiB/s', '2 KiB/s', '4 KiB/s']))
  expect(activity.querySelectorAll('svg rect')).toHaveLength(2)

  // 两个通道共用纵轴；过期峰值不能让当前速度的图柱长期缩小。
  expect(readText(activity, 'figcaption')).toEqual(['网络与写盘 · 最近 60 秒'])
  expect(activity.querySelector('svg rect:not(.disk)')?.getAttribute('height')).toBe('48')
  // 恢复焦点要求重读宿主；磁盘计量缺失时没有样本，不把它视为零写入。
  clock += 61_000
  active[0] = { ...transfer, bytesPerSecond: 256, diskWriteBytesPerSecond: null }
  window.dispatchEvent(new Event('focus'))
  await vi.waitFor(() => expect(rates(root, transfer.name)).toEqual(['256 B/s', '—', '256 B/s', '—']))
  expect(activity.querySelectorAll('svg rect')).toHaveLength(1)
  expect(activity.querySelector('svg rect')?.getAttribute('height')).toBe('96')
})
