import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import { defaults } from '@/desktop/preferences'
import { usePreferencesStore } from '@/stores/preferences'
import type { RemoteModImage } from '../../../src/features/mods/model'
import { remoteHost, remoteItem, remoteReady, sites } from './remote'
import { button, diagnosticId, element, game, mountMods, notifications, otherGame, select, t } from './workspace'

type DescriptionReply = { description: string, images: RemoteModImage[] }

const path = '/mods?tab=remote'
const modalSelector = 'dialog.remote-description'
const bodySelector = '.remote-description__body'
const gallerySelector = '.remote-description__gallery'
const picture = (dialog: HTMLDialogElement) => element<HTMLImageElement>(dialog, `${gallerySelector} img`)
const closeButton = (dialog: HTMLDialogElement) => element<HTMLButtonElement>(dialog, '.remote-description__close')
// 封面与站点照片使用不同地址，才能区分回退顺序和目录小图是否受影响。
const cover = { thumbnail: 'https://example.test/cover-small.jpg', preview: 'https://example.test/cover.jpg' }
const screenshot = { thumbnail: 'https://example.test/photo-small.jpg', preview: 'https://example.test/photo.jpg' }
const anotherScreenshot = { thumbnail: 'https://example.test/another-photo.jpg' }

test('Nexus 无需安装或密钥，点击后才将作者介绍显示为纯文本', async () => {
  const host = remoteHost()
  // 未安装的游戏与未配置的密钥是下载限制，不应拦住公开介绍。
  host.remoteMods.sources.mockResolvedValue({ ...sites, providers: ['nexus'] })
  const pending = Promise.withResolvers<DescriptionReply>()
  host.remoteMods.description.mockReturnValueOnce(pending.promise)
  const { root } = await mountMods(host, `${path}&game=${otherGame.id}`)
  const panel = await remoteReady(root)
  const dialog = element<HTMLDialogElement>(panel, modalSelector)
  // 目录加载不预取正文，原站链接也不应重新占据列表中的位置。
  expect(host.remoteMods.description).not.toHaveBeenCalled()
  expect(panel.querySelector(`.remote-row a[href="${remoteItem.url}"]`)).toBeNull()
  expect(dialog.open).toBe(false)
  expect(button(panel, 'mods.remote.chooseFile').disabled).toBe(true)
  button(panel, 'mods.remote.viewDescription').click()
  await nextTick()
  expect(host.remoteMods.description).toHaveBeenCalledExactlyOnceWith(otherGame.id, 'nexus', remoteItem.id)
  // 在网络回执到达前，弹窗应已显示所选条目的身份和原站入口。
  expect(dialog.open).toBe(true)
  const header = element(dialog, '.remote-description__header')
  const title = element(header, 'h3')
  // 加载正文之前，辅助技术已能识别对话框的标题与关闭入口。
  expect(title.id).toBe(dialog.getAttribute('aria-labelledby'))
  expect(title.textContent).toBe(remoteItem.name)
  expect(header.textContent).toContain(t('mods.remote.descriptionAuthor', { author: remoteItem.author! }))
  expect(header.textContent).toContain(remoteItem.category)
  expect(element(header, '.remote-description__provider').textContent).toBe(t('mods.remote.sources.nexus'))
  expect(closeButton(dialog).getAttribute('aria-label')).toBe(t('game.common.close'))
  expect(closeButton(dialog).hasAttribute('autofocus')).toBe(true)
  expect(element(dialog, bodySelector).textContent).toContain(t('mods.remote.descriptionLoading'))
  expect(element<HTMLAnchorElement>(dialog, '.remote-description__footer a').href).toBe(remoteItem.url)

  // 两站分别返回 HTML 和 BBCode，实体还原后不应再次解释为标记。
  pending.resolve({ description: [
    '<p>Notes &amp; tips<br>Open <a href="https://example.test/guide">the guide</a>.</p>',
    '<div>[size=5][b]Setup[/b][/size][list][*]First file[*]Second file[/list]</div>',
    '[url=https://example.test/help]Read more[/url]\nLiteral: &lt;img src=x&gt;, 1 < 2.',
    // 外站可放入带副作用的资源标签，但不能因此触发加载或执行。
    '<img src="https://example.test/tracker" onerror="throw new Error()">',
    '<iframe src="https://example.test/embed">hidden frame</iframe><svg><text>hidden vector</text></svg>',
    '<script>hidden script</script><style>hidden style</style>[img]https://example.test/bbcode[/img]',
  ].join(''), images: [] })
  const body = element(dialog, bodySelector)
  // 文本换行保留段落和列表层次；链接只保留作者写的可读名称。
  await vi.waitFor(() => expect(body.textContent).toBe(
    'Notes & tips\nOpen the guide.\n\nSetup\n• First file\n• Second file\n\nRead more\nLiteral: <img src=x>, 1 < 2.',
  ))
  expect(body.querySelector('a, img, iframe, svg, script, style')).toBeNull()
  expect(dialog.querySelector(gallerySelector)).toBeNull()
  // 看介绍不是选择附件，也不是打开浏览器。
  expect(host.remoteMods.details).not.toHaveBeenCalled()
  expect(host.openWebLink).not.toHaveBeenCalled()
})

test('没有介绍图片或读取失败时使用目录封面，原站入口始终可访问', async () => {
  const host = remoteHost()
  host.remoteMods.catalog.mockResolvedValue({ items: [{ ...remoteItem, image: cover }], more: false })
  // 空白富文本是正常的缺省介绍，不该走网络错误和诊断通知。
  host.remoteMods.description.mockResolvedValueOnce({ description: '<p>&nbsp;</p>', images: [] })
    .mockResolvedValueOnce({ error: '介绍读取失败', operationId: diagnosticId })
  const { root } = await mountMods(host, path)
  const panel = await remoteReady(root)
  const dialog = element<HTMLDialogElement>(panel, modalSelector)
  const view = button(panel, 'mods.remote.viewDescription')
  view.click()
  await vi.waitFor(() => expect(dialog.textContent).toContain(t('mods.remote.descriptionEmpty')))
  expect(picture(dialog).src).toBe(cover.preview)
  element<HTMLAnchorElement>(dialog, '.remote-description__footer a').click()
  expect(host.openWebLink).toHaveBeenLastCalledWith(remoteItem.url)
  closeButton(dialog).click()
  expect(dialog.open).toBe(false)

  // 读取失败不关闭弹窗，否则用户会失去原站入口。
  view.click()
  // 结构化失败沿用宿主的诊断编号，而不是被当作一份空白介绍。
  await vi.waitFor(() => expect(notifications(`${t('mods.remote.descriptionFailed')} [诊断 ${diagnosticId}]`)).toHaveLength(1))
  expect(dialog.open).toBe(true)
  expect(element(dialog, bodySelector).textContent).toBe(t('mods.remote.descriptionFailed'))
  expect(picture(dialog).src).toBe(cover.preview)
  element<HTMLAnchorElement>(dialog, '.remote-description__footer a').click()
  expect(host.openWebLink).toHaveBeenCalledTimes(2)
  expect(host.openWebLink).toHaveBeenLastCalledWith(remoteItem.url)
  // Happy DOM 不执行 Esc 默认动作；验证取消未被阻止，再用原生表单完成关闭。
  expect(dialog.dispatchEvent(new Event('cancel', { cancelable: true }))).toBe(true)
  element<HTMLFormElement>(dialog, 'form[method="dialog"]').requestSubmit()
  await nextTick()
  expect(dialog.open).toBe(false)
  expect(dialog.querySelector(gallerySelector)).toBeNull()
})

test('关闭后可查看另一条目，迟到的介绍不能重开或覆盖弹窗', async () => {
  const host = remoteHost()
  const anotherItem = { ...remoteItem, id: 48, name: 'Harbor FX' }
  host.remoteMods.catalog.mockResolvedValue({ items: [remoteItem, anotherItem], more: false })
  // 模拟两个请求倒序返回，故意让第一份正文最后才就绪。
  const pending = Promise.withResolvers<DescriptionReply>()
  host.remoteMods.description.mockReturnValueOnce(pending.promise)
    .mockResolvedValueOnce({ description: '<p>New author comment</p><p>Second paragraph.</p>', images: [anotherScreenshot] })
  const { root } = await mountMods(host, path)
  const panel = await remoteReady(root)
  const dialog = element<HTMLDialogElement>(panel, modalSelector)
  button(element(panel, '.remote-row:first-child'), 'mods.remote.viewDescription').click()
  await nextTick()
  closeButton(dialog).click()
  expect(dialog.open).toBe(false)
  button(element(panel, '.remote-row:last-child'), 'mods.remote.viewDescription').click()
  await nextTick()
  expect(host.remoteMods.description).toHaveBeenLastCalledWith(game.id, 'gamebanana', anotherItem.id)
  const text = 'New author comment\n\nSecond paragraph.'
  await vi.waitFor(() => expect(element(dialog, bodySelector).textContent).toBe(text))
  // 检查迟到回执和 close 事件：均不能改动后来打开的标题、正文或图片。
  dialog.dispatchEvent(new Event('close'))
  pending.resolve({ description: 'Old comment', images: [screenshot] })
  await pending.promise
  await nextTick()
  expect(element(dialog, 'h3').textContent).toBe(anotherItem.name)
  expect(element(dialog, bodySelector).textContent).toBe(text)
  expect(picture(dialog).src).toBe(anotherScreenshot.thumbnail)
  expect(document.querySelector(`img[src="${screenshot.preview}"]`)).toBeNull()
  closeButton(dialog).click()
  expect(dialog.open).toBe(false)
})

test.each(['翻页', '换来源', '换游戏'])('%s 后迟到的作者介绍不再展示', async (change) => {
  const host = remoteHost()
  const pending = Promise.withResolvers<DescriptionReply>()
  host.remoteMods.description.mockReturnValueOnce(pending.promise)
  const { root } = await mountMods(host, path)
  const panel = await remoteReady(root)
  const dialog = element<HTMLDialogElement>(panel, modalSelector)
  button(panel, 'mods.remote.viewDescription').click()
  await nextTick()
  expect(dialog.open).toBe(true)
  // 页码、来源和游戏都会改变条目所属目录，必须使旧会话与其图片失效。
  if (change === '翻页') {
    button(panel, 'mods.remote.nextPage').click()
    await vi.waitFor(() => expect(host.remoteMods.catalog).toHaveBeenLastCalledWith(game.id, 'gamebanana', '', 2))
  } else if (change === '换来源') {
    await select(element<HTMLSelectElement>(panel, 'select'), 'nexus')
    await vi.waitFor(() => expect(host.remoteMods.catalog).toHaveBeenLastCalledWith(game.id, 'nexus', '', 1))
  } else {
    await select(element<HTMLSelectElement>(root, '.game-picker select'), otherGame.id)
    await vi.waitFor(() => expect(host.remoteMods.catalog).toHaveBeenLastCalledWith(otherGame.id, 'gamebanana', '', 1))
  }
  // 等新目录就绪后再交付旧回执，避免只验证切换中短暂的空白状态。
  await remoteReady(root)
  expect(dialog.open).toBe(false)
  // 目录切换后，迟到的成功回执也不能重新打开弹窗。
  pending.resolve({ description: 'Old comment', images: [screenshot] })
  await pending.promise
  await nextTick()
  expect(dialog.open).toBe(false)
  expect(dialog.textContent).not.toContain('Old comment')
  expect(document.querySelector(`img[src="${screenshot.preview}"]`)).toBeNull()
})

test('相册只请求当前照片，照片全部失败后才尝试封面，重新打开会重置', async () => {
  const host = remoteHost()
  const unsafeSource = 'javascript:alert(1)'
  host.remoteMods.catalog.mockResolvedValue({ items: [{ ...remoteItem, image: cover }], more: false })
  host.remoteMods.description.mockResolvedValue({
    description: 'Gallery',
    images: [screenshot, { thumbnail: unsafeSource }, anotherScreenshot],
  })
  const { root, pinia } = await mountMods(host, path)
  const panel = await remoteReady(root)
  const dialog = element<HTMLDialogElement>(panel, modalSelector)
  const view = button(panel, 'mods.remote.viewDescription')
  view.click()
  await vi.waitFor(() => expect(dialog.querySelector(`${gallerySelector} img`)?.getAttribute('src')).toBe(screenshot.preview))
  const scroll = element(dialog, '.remote-description__scroll')
  const first = picture(dialog)
  const previous = element<HTMLButtonElement>(dialog, '.remote-description__previous')
  const next = element<HTMLButtonElement>(dialog, '.remote-description__next')
  const position = element(dialog, 'figcaption [role="status"]')
  // 无效地址不得计入相册，也不能用隐藏节点预先加载非当前照片。
  expect(dialog.querySelectorAll('img')).toHaveLength(1)
  expect(first.getAttribute('alt')).toBe(t('mods.remote.descriptionImage', { name: remoteItem.name }))
  expect(first.getAttribute('referrerpolicy')).toBe('no-referrer')
  expect(previous.getAttribute('aria-label')).toBe(t('mods.remote.descriptionPrevious'))
  expect(next.getAttribute('aria-label')).toBe(t('mods.remote.descriptionNext'))
  expect(position.textContent).toBe(t('mods.remote.descriptionPosition', { current: 1, count: 2 }))

  // 上一张在首图循环到末图。旧节点的失败事件不能丢弃已离开的来源。
  previous.click()
  await nextTick()
  expect(picture(dialog).src).toBe(anotherScreenshot.thumbnail)
  expect(position.textContent).toBe(t('mods.remote.descriptionPosition', { current: 2, count: 2 }))
  first.dispatchEvent(new Event('error'))
  next.click()
  await nextTick()
  expect(picture(dialog).src).toBe(screenshot.preview)

  // 大图失败用同一张缩略图；两者均失败才跳到相邻照片，随后才考虑封面。
  for (const source of [screenshot.thumbnail, anotherScreenshot.thumbnail, cover.preview, cover.thumbnail]) {
    picture(dialog).dispatchEvent(new Event('error'))
    await nextTick()
    expect(picture(dialog).src).toBe(source)
    expect(dialog.querySelectorAll('img')).toHaveLength(1)
  }
  expect(dialog.querySelector('figcaption')).toBeNull()
  picture(dialog).dispatchEvent(new Event('error'))
  await nextTick()
  expect(dialog.querySelector(gallerySelector)).toBeNull()
  // 详情的图片失败不应移除目录行仍然可用的小图。
  expect(element<HTMLImageElement>(panel, '.remote-row img').src).toBe(cover.thumbnail)

  // 关闭后同一条目也要重新从第一张开始，不能带回失败表和滚动节点。
  closeButton(dialog).click()
  view.click()
  await vi.waitFor(() => expect(dialog.querySelector(`${gallerySelector} img`)?.getAttribute('src')).toBe(screenshot.preview))
  expect(element(dialog, '.remote-description__scroll')).not.toBe(scroll)
  first.dispatchEvent(new Event('error'))
  await nextTick()
  expect(picture(dialog).src).toBe(screenshot.preview)

  // 非首图关闭后也必须回到首图，而非只重置失败来源。
  element<HTMLButtonElement>(dialog, '.remote-description__next').click()
  await nextTick()
  expect(picture(dialog).src).toBe(anotherScreenshot.thumbnail)
  closeButton(dialog).click()
  view.click()
  await vi.waitFor(() => expect(dialog.querySelector(`${gallerySelector} img`)?.getAttribute('src')).toBe(screenshot.preview))

  // 已打开的相册需响应运行时语言变更，不要求用户重新打开。
  vi.stubGlobal('ssmt4Preferences', { set: async () => ({ ...defaults, language: 'en' }) })
  await usePreferencesStore(pinia).update(['language', 'en'])
  expect(element(dialog, '.remote-description__previous').getAttribute('aria-label')).toBe('Previous image')
  expect(element(dialog, '.remote-description__next').getAttribute('aria-label')).toBe('Next image')
  expect(element(dialog, 'figcaption [role="status"]').textContent).toBe('Image 1 of 2')
  expect(picture(dialog).getAttribute('alt')).toBe(`Image for ${remoteItem.name}`)
  expect(element(dialog, '.remote-description__footer a').textContent?.trim()).toBe('Open original website')
})

test('离开远程分区后，迟到的详情错误不会产生通知或覆盖新分区', async () => {
  const host = remoteHost()
  const pending = Promise.withResolvers<DescriptionReply>()
  host.remoteMods.description.mockReturnValueOnce(pending.promise)
  const { root, router } = await mountMods(host, path)
  const panel = await remoteReady(root)
  button(panel, 'mods.remote.viewDescription').click()
  await nextTick()
  expect(element<HTMLDialogElement>(panel, modalSelector).open).toBe(true)

  // 宿主回执可在面板卸载后送达，不能留下顶层对话框或全局错误通知。
  await router.replace('/mods?tab=local')
  await nextTick()
  pending.reject(new Error('旧条目的错误'))
  await expect(pending.promise).rejects.toThrow('旧条目的错误')
  await nextTick()
  expect(root.querySelector(modalSelector)).toBeNull()
  expect(document.querySelector(`${modalSelector}[open]`)).toBeNull()
  expect(notifications(t('mods.remote.descriptionFailed'))).toHaveLength(0)
})
