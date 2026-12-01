import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { RemoteModPage } from '../../../src/features/mods/model'
import { indexUrl, remoteHost, remoteItem, remoteReady, sites } from './remote'
import { button, diagnosticId, element, enter, game, mountMods, notifications, otherGame, select, t } from './workspace'

const path = '/mods?tab=remote'

test('目录翻页使用最近一次提交的关键词，换来源重置到第一页', async () => {
  const host = remoteHost()
  const firstPage = Promise.withResolvers<RemoteModPage>()
  host.remoteMods.catalog.mockReturnValueOnce(firstPage.promise)
  const { root } = await mountMods(host, path)
  const panel = element(root, '.remote-mods')
  // 读取中关闭刷新入口；未完成的页不能混入其他来源的旧条目。
  await vi.waitFor(() => expect(panel.textContent).toContain(t('mods.remote.loading')))
  expect(button(panel, 'mods.actions.refresh').disabled).toBe(true)
  firstPage.resolve({ items: [remoteItem], more: true })
  await remoteReady(root)
  expect(host.remoteMods.sources).toHaveBeenLastCalledWith(game.id)
  expect(host.remoteMods.catalog).toHaveBeenLastCalledWith(game.id, 'gamebanana', '', 1)
  // 列表保留区分资源所需的作者与分类；安装路径在选择附件时核对。
  expect(panel.textContent).toContain(remoteItem.author)
  expect(panel.textContent).toContain(remoteItem.category)

  const search = element<HTMLInputElement>(panel, 'input[type="search"]')
  await enter(search, '  lantern  ')
  button(panel, 'mods.remote.search').click()
  await remoteReady(root)
  expect(host.remoteMods.catalog).toHaveBeenLastCalledWith(game.id, 'gamebanana', 'lantern', 1)
  // 翻页沿用已提交关键词，不受未提交输入影响。
  await enter(search, 'draft')
  const previous = button(panel, 'mods.remote.previousPage')
  const next = button(panel, 'mods.remote.nextPage')
  expect(previous.disabled).toBe(true)
  host.remoteMods.catalog.mockResolvedValueOnce({ items: [], more: false })
  next.click()
  await vi.waitFor(() => expect(panel.textContent).toContain(t('mods.remote.noResults')))
  expect(host.remoteMods.catalog).toHaveBeenLastCalledWith(game.id, 'gamebanana', 'lantern', 2)
  expect(previous.disabled).toBe(false)
  expect(next.disabled).toBe(true)
  previous.click()
  await remoteReady(root)
  expect(host.remoteMods.catalog).toHaveBeenLastCalledWith(game.id, 'gamebanana', 'lantern', 1)
  next.click()
  await remoteReady(root)
  expect(previous.disabled).toBe(false)

  // 换来源是新查询，改用编辑框当前值并清除旧页码。
  const provider = element<HTMLSelectElement>(panel, 'select')
  await select(provider, 'nexus')
  await remoteReady(root)
  expect(host.remoteMods.catalog).toHaveBeenLastCalledWith(game.id, 'nexus', 'draft', 1)
  expect(search.getAttribute('aria-label')).toContain('Nexus Mods')
  expect(button(panel, 'mods.remote.chooseFile').disabled).toBe(true)
  expect(previous.disabled).toBe(true)
})

test('来源失败后可重新读取；同步缺失和仅支持原站分别提示', async () => {
  const host = remoteHost()
  host.remoteMods.sources.mockResolvedValueOnce({ error: '站点读取失败', operationId: diagnosticId })
    .mockResolvedValueOnce({ ...sites, available: false, providers: [] })
    .mockResolvedValueOnce({ ...sites, providers: [] })
  const { root } = await mountMods(host, path)
  const panel = element(root, '.remote-mods')
  await vi.waitFor(() => expect(notifications(`站点读取失败 [诊断 ${diagnosticId}]`)).toHaveLength(1))
  // 第一次刷新证实缺同步资源，第二次才明确只有原站。
  const refresh = button(panel, 'mods.actions.refresh')
  refresh.click()
  await vi.waitFor(() => expect(panel.textContent).toContain(t('mods.remote.syncResources')))
  expect(panel.querySelector('[role="alert"]')).toBeNull()
  refresh.click()
  await vi.waitFor(() => expect(panel.textContent).toContain(t('mods.remote.noCatalog')))
  // 没有目录协议时仍应提供原站，不尝试调用空来源目录。
  expect(element<HTMLAnchorElement>(panel, `a[href="${indexUrl}"]`).target).toBe('_blank')
  expect(host.remoteMods.catalog).not.toHaveBeenCalled()
})

test('换游戏清除搜索，迟到的上一局目录不能覆盖新游戏', async () => {
  const host = remoteHost()
  const { root } = await mountMods(host, path)
  const panel = await remoteReady(root)
  // 先停住已经送达宿主的旧请求，再切换游戏，才能检验乱序回执。
  const old = Promise.withResolvers<RemoteModPage>()
  host.remoteMods.catalog.mockReturnValueOnce(old.promise)
  await enter(element<HTMLInputElement>(panel, 'input[type="search"]'), 'old game')
  button(panel, 'mods.remote.search').click()
  await vi.waitFor(() => expect(host.remoteMods.catalog).toHaveBeenLastCalledWith(game.id, 'gamebanana', 'old game', 1))
  const anotherItem = { ...remoteItem, name: 'Harbor FX' }
  host.remoteMods.catalog.mockResolvedValueOnce({ items: [anotherItem], more: false })
  await select(element<HTMLSelectElement>(root, '.game-picker select'), otherGame.id)
  await vi.waitFor(() => expect(panel.querySelector('.mod-name')?.textContent).toBe(anotherItem.name))
  expect(host.remoteMods.catalog).toHaveBeenLastCalledWith(otherGame.id, 'gamebanana', '', 1)
  // 切换游戏会清空来源并重建搜索表单，旧输入框已不在页面上。
  expect(element<HTMLInputElement>(panel, 'input[type="search"]').value).toBe('')
  // 原站仍可访问，但没有任务号不能受理下载。
  expect(button(panel, 'mods.remote.chooseFile').disabled).toBe(true)
  // 旧回执实际交付并刷新 DOM 后，再确认没有覆盖当前目录。
  old.resolve({ items: [remoteItem], more: true })
  await old.promise
  await nextTick()
  expect(panel.querySelector('.mod-name')?.textContent).toBe(anotherItem.name)
})

test('原站通过桌面浏览器打开，拒绝和诊断错误都通知用户', async () => {
  const host = remoteHost()
  const { root } = await mountMods(host, path)
  const panel = await remoteReady(root)
  element<HTMLAnchorElement>(panel, `a[href="${indexUrl}"]`).click()
  expect(host.openWebLink).toHaveBeenLastCalledWith(indexUrl)
  host.openWebLink.mockResolvedValueOnce(false)
  // 中键路径也经过宿主，并取消浏览器默认新标签页行为。
  button(panel, 'mods.remote.viewDescription').click()
  await nextTick()
  const description = element<HTMLDialogElement>(panel, 'dialog.remote-description[open]')
  const itemLink = element<HTMLAnchorElement>(description, `a[href="${remoteItem.url}"]`)
  const aux = new MouseEvent('auxclick', { button: 1, bubbles: true, cancelable: true })
  itemLink.dispatchEvent(aux)
  expect(aux.defaultPrevented).toBe(true)
  await vi.waitFor(() => expect(notifications(t('mods.remote.openSiteFailed'))).toHaveLength(1))
  host.openWebLink.mockResolvedValueOnce({ error: '浏览器未安装', operationId: diagnosticId })
  itemLink.click()
  await vi.waitFor(() => expect(notifications(`${t('mods.remote.openSiteFailed')} [诊断 ${diagnosticId}]`)).toHaveLength(1))
  expect(host.openWebLink).toHaveBeenLastCalledWith(remoteItem.url)
})

test('列表只加载小图，点击才预览；图片失败不影响选择附件', async () => {
  const host = remoteHost()
  const image = { thumbnail: 'https://example.test/small.jpg', preview: 'https://example.test/large.jpg' }
  host.remoteMods.catalog.mockResolvedValue({ items: [{ ...remoteItem, image }], more: false })
  const { root } = await mountMods(host, path)
  const panel = await remoteReady(root)
  // 在用户选中图片以前不能把大图放进 DOM，否则浏览器会提前发起请求。
  const small = element<HTMLImageElement>(panel, '.remote-row img')
  expect(small.src).toBe(image.thumbnail)
  expect(panel.querySelector(`img[src="${image.preview}"]`)).toBeNull()
  element<HTMLButtonElement>(panel, '.remote-row__icon').click()
  await nextTick()
  const large = element<HTMLImageElement>(panel, 'dialog[open] img')
  expect(large.src).toBe(image.preview)
  // 大图失效时用已有小图，不调用附件服务、不改动下载状态。
  large.dispatchEvent(new Event('error'))
  await nextTick()
  expect(element<HTMLImageElement>(panel, 'dialog[open] img').src).toBe(image.thumbnail)
  // 列表图也失败时退回原下载图标，选择附件仍然针对同一条目。
  element<HTMLDialogElement>(panel, 'dialog[open]').close()
  small.dispatchEvent(new Event('error'))
  await nextTick()
  expect(panel.querySelector('.remote-row__icon img')).toBeNull()
  expect(host.remoteMods.details).not.toHaveBeenCalled()
  button(panel, 'mods.remote.chooseFile').click()
  await vi.waitFor(() => expect(host.remoteMods.details).toHaveBeenCalledWith(game.id, 'gamebanana', remoteItem.id))
})
