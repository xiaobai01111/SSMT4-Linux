import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import App from '@/App.vue'
import type { ProtonReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, notice, readText } from './dom'
import { downloadsHost, job, launcherInstallerJob } from './downloads'

// 两个真实范围内的长任务号会超出 JS 的数字安全整数。
const newest = '9223372036854775806'
const older = '9223372036854775790'

test('历史深链接展开并聚焦原始任务号，分页不会丢掉失败详情', async () => {
  const recent = { ...job(newest, 'Broken runtime', 'failed'), error: 'checksum mismatch' }
  const { bridge, history } = downloadsHost([], [recent])
  history.nextCursor = newest
  const { root } = await mountSurface(App, { path: `/downloads?job=${newest}`,
    globals: { ssmt4Desktop: { databaseReady: true, downloads: bridge } } })
  const section = root.querySelector<HTMLDetailsElement>('details.history')!
  // 初次渲染历史仍为空；深链接需要等实际任务出现在宿主首屏。
  await vi.waitFor(() => expect(document.activeElement?.id).toBe(`download-${newest}`))
  expect(section.open).toBe(true)
  expect(section.querySelector('summary')?.textContent).toBe('历史记录 (1+)')
  // 来源导航分别返回资源包设置和远程 Mod 目录，不会提交下载。
  for (const library of ['proton', 'dxvk', 'vkd3d'])
    expect(root.querySelector(`nav.sources a[href="/settings?component=${library}"]`)).not.toBeNull()
  expect(root.querySelector('nav.sources a[href="/settings?section=mod-management"]')).not.toBeNull()
  expect(root.querySelector('nav.sources a[href="/mods?tab=remote"]')).not.toBeNull()
  expect(root.textContent).toContain('目前没有运行中的任务。')
  expect(root.textContent).toContain('没有等待或暂停的任务。')

  // 长任务号原样显示，也原样作为宿主分页游标；加载尾页不替换历史首屏。
  const detail = section.querySelector(`#download-${newest} details`)!
  detail.querySelector('summary')!.click()
  expect(detail.open).toBe(true)
  // 浏览器会折叠插值和分隔符之间的空白，但任务号不能发生任何变化。
  expect(detail.querySelector('p')?.textContent?.replace(/\s+/g, ' ').trim()).toBe(`checksum mismatch · 任务 #${newest}`)
  bridge.list.mockResolvedValueOnce({ value: { items: [job(older, 'Older release', 'complete')],
    nextCursor: null, historyRevision: '1' } })
  button(section, '加载更早记录').click()
  await vi.waitFor(() => expect(readText(section, 'li .summary > h3')).toEqual(['Broken runtime', 'Older release']))
  expect(bridge.list).toHaveBeenLastCalledWith('history', newest)
  expect(section.querySelector('summary')?.textContent).toBe('历史记录 (2)')
  expect(section.querySelector(`#download-${newest} details[open]`)).toBe(detail)
})

test('启动器安装包成功历史以下载完成显示宿主保存路径', async () => {
  const installer = launcherInstallerJob('9223372036854775802', 'complete')
  // 校验失败的任务可留下计划路径，但未发布的文件不能标为已保存。
  const failed = { ...launcherInstallerJob(older, 'failed'), error: 'checksum mismatch' }
  const { bridge } = downloadsHost([], [installer, failed])
  const { root } = await mountSurface(App, { path: `/downloads?job=${installer.jobId}`,
    globals: { ssmt4Desktop: { databaseReady: true, downloads: bridge } } })
  await vi.waitFor(() => expect(document.activeElement?.id).toBe(`download-${installer.jobId}`))
  // 用成功任务的深链接定位保存路径，任务名相同也不能匹配到失败回执。
  const completed = root.querySelector(`#download-${installer.jobId}`)!
  expect(completed.textContent).toContain('安装包下载完成')
  expect(completed.querySelector('code')?.textContent).toBe(installer.destinationPath)
  const failure = root.querySelector(`#download-${older}`)!
  expect(failure.textContent).toContain('安装包下载失败')
  expect(failure.querySelector('code')).toBeNull()
})

test('仅确认清空并收到成功回执后移除历史，不删除仍在排队的任务', async () => {
  const { bridge, history } = downloadsHost([job('88', 'Queued runtime', 'queued')], [job(newest, 'Installed release', 'complete')])
  const cleared = Promise.withResolvers<ProtonReply<null>>()
  bridge.clearHistory.mockReturnValue(cleared.promise)
  const { root } = await mountSurface(App, { path: `/downloads?job=${newest}`,
    globals: { ssmt4Desktop: { databaseReady: true, downloads: bridge } } })
  const dialog = root.querySelector<HTMLDialogElement>('dialog[aria-labelledby="clear-title"]')!
  await vi.waitFor(() => expect(root.querySelector('details.history[open]')).not.toBeNull())

  // 首次对话框选择保留，不应发送清空请求。
  button(root, '清空全部历史').click()
  expect(dialog.open).toBe(true)
  expect(dialog.textContent).toContain('包括未加载的记录')
  button(dialog, '保留记录').click()
  expect(dialog.open).toBe(false)
  expect(bridge.clearHistory).not.toHaveBeenCalled()
  expect(root.querySelector(`#download-${newest}`)).not.toBeNull()

  // 确认发出后仍保留旧页；未承诺成功时第二次清空必须不可用。
  button(root, '清空全部历史').click()
  button(dialog, '确认清空').click()
  await nextTick()
  expect(button(root, '正在清空…').disabled).toBe(true)
  expect(root.querySelector(`#download-${newest}`)).not.toBeNull()
  expect(bridge.clearHistory).toHaveBeenCalledExactlyOnceWith()
  // 请求在途时弹窗必须保持打开，用户不能在同一份历史上重复发起清空。
  expect(dialog.open).toBe(true)
  // 清空成功后宿主切换世代，旧首屏不再有权回填历史。
  history.items = []
  history.historyRevision = '2'
  cleared.resolve({ value: null })
  await vi.waitFor(() => expect(document.querySelector('.el-message.app-feedback')?.textContent).toContain('已清空下载历史。'))
  // 成功回执后弹窗必须关闭；确认按钮不能靠表单提交关闭，因为它在请求期间会被禁用。
  expect(dialog.open).toBe(false)
  expect(root.querySelector('details.history')?.textContent).toContain('暂无下载记录。')
  expect(root.querySelector('#download-88')?.textContent).toContain('Queued runtime')
  expect(bridge.cancel).not.toHaveBeenCalled()
})

test('清空失败时保留弹窗与历史，用户可在同一份历史上重试', async () => {
  const { bridge } = downloadsHost([], [job(newest, 'Installed release', 'complete')])
  bridge.clearHistory.mockResolvedValueOnce({ error: '写入失败', operationId: 'cafe-1-2' })
  const { root } = await mountSurface(App, { path: `/downloads?job=${newest}`,
    globals: { ssmt4Desktop: { databaseReady: true, downloads: bridge } } })
  const dialog = root.querySelector<HTMLDialogElement>('dialog[aria-labelledby="clear-title"]')!
  await vi.waitFor(() => expect(root.querySelector('details.history[open]')).not.toBeNull())

  button(root, '清空全部历史').click()
  button(dialog, '确认清空').click()
  // 宿主拒绝后必须留下弹窗：通知只在窗口右上角，不能让用户失去重试入口。
  await vi.waitFor(() => expect(notice('写入失败')).toBeDefined())
  expect(dialog.open).toBe(true)
  expect(root.querySelector(`#download-${newest}`)).not.toBeNull()

  // 同一份历史重新确认可以成功，历史随回执清空。
  bridge.clearHistory.mockResolvedValueOnce({ value: null })
  button(dialog, '确认清空').click()
  await vi.waitFor(() => expect(dialog.open).toBe(false))
  expect(bridge.clearHistory).toHaveBeenCalledTimes(2)
})

test('静态浏览器只提示下载的桌面限制，独立打开时返回首页', async () => {
  vi.stubEnv('DEV', false)
  onTestFinished(() => { vi.unstubAllEnvs() })
  const { root, router } = await mountSurface(App, { path: '/downloads' })
  expect(root.querySelector('h1')?.textContent).toBe('下载中心')
  expect(root.querySelector('#queue-title')).toBeNull()
  await vi.waitFor(() => expect(notice('请在桌面应用中管理下载任务。')).toBeDefined())
  // 无可用宿主时仍保留真实路由，不呈现一个可点击的空队列。
  root.querySelector<HTMLButtonElement>('button[aria-label="返回"]')!.click()
  await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('home'))
})
