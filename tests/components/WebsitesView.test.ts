import { IDBFactory } from 'fake-indexeddb'
import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import { accessBookmarks } from '@/features/storage/bookmarks'
import WebsitesView from '@/views/WebsitesView.vue'
import { mountSurface } from './support/mount'

async function mountWebsites(openWebLink = vi.fn()) {
  const database = new IDBFactory()
  // 用独立 IndexedDB 代替系统存储；表单仍经过项目真实的事务与地址校验。
  const { root } = await mountSurface(WebsitesView, {
    path: '/websites', globals: { indexedDB: database, ssmt4Desktop: { openWebLink } },
  })
  const dialog = root.querySelector('dialog')!
  // 原生对话框关闭时表单仍挂载；校验与提交继续走实际输入控件。
  const name = dialog.querySelector<HTMLInputElement>('input[autocomplete="off"]')!
  const url = dialog.querySelector<HTMLInputElement>('input[type="url"]')!
  const save = dialog.querySelector<HTMLButtonElement>('button[type="submit"]')!
  return { root, dialog, name, url, save }
}

function enter(input: HTMLInputElement, value: string) {
  // 浏览器编辑会发出 input，直接赋值不能更新 Vue 的草稿。
  input.value = value
  input.dispatchEvent(new Event('input', { bubbles: true }))
}

async function button(root: ParentNode, text: string) {
  const match = [...root.querySelectorAll('button')].find(button => button.textContent?.trim() === text)
  expect(match, text).toBeDefined()
  match!.click()
  await nextTick()
}

test('地址校验和重复收藏保留编辑内容；删除前必须明确确认', async () => {
  const { root, dialog, name, url, save } = await mountWebsites()
  await button(root, '添加网址')
  await vi.waitFor(() => expect(dialog.open).toBe(true))
  // 空名称与错误地址要标记不同字段，不能把两类错误都报成打开失败。
  save.click()
  await vi.waitFor(() => expect(name.getAttribute('aria-invalid')).toBe('true'))
  enter(name, ' 私人运行时 ')
  enter(url, 'file:///tmp/runtime')
  save.click()
  await vi.waitFor(() => expect(url.getAttribute('aria-invalid')).toBe('true'))
  expect(dialog.open).toBe(true)

  // 省略尾斜杠的地址以规范形式保存，必须与后面的重复检查一致。
  enter(url, 'https://runtime.example')
  save.click()
  await vi.waitFor(() => expect(dialog.open).toBe(false))
  expect(root.querySelector('a[href="https://runtime.example/"]')?.textContent).toContain('私人运行时')
  await button(root, '添加网址')
  enter(name, '同地址的另一名称')
  enter(url, 'https://runtime.example/')
  save.click()
  await vi.waitFor(() => expect(document.body.textContent).toContain('这个网址已经收藏。'))
  expect(name.value).toBe('同地址的另一名称')
  await button(dialog, '取消')

  // 第一次删除按钮只切到确认视图，点取消仍能从持久化记录重开编辑。
  root.querySelector<HTMLButtonElement>('button[aria-label="编辑网址 · 私人运行时"]')!.click()
  await nextTick()
  await button(dialog, '删除网址')
  expect(dialog.textContent).toContain('私人运行时')
  expect(await accessBookmarks()).toHaveLength(1)
  await button(dialog, '取消')
  // 取消确认不应从可访问名称中移除该记录，仍可再次进入确认。
  root.querySelector<HTMLButtonElement>('button[aria-label="编辑网址 · 私人运行时"]')!.click()
  await nextTick()
  await button(dialog, '删除网址')
  save.click()
  await vi.waitFor(() => expect(root.querySelector('a[href="https://runtime.example/"]')).toBeNull())
  expect(await accessBookmarks()).toEqual([])
})

test('重新聚焦同步另一窗口的收藏；搜索无结果可清除并重新打开站点', async () => {
  const openWebLink = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true)
  const { root } = await mountWebsites(openWebLink)
  await accessBookmarks({ next: { name: '跨窗资源', url: 'https://assets.example' } })
  // 列表从真实存储重读，而非测试直接向页面插入书签。
  window.dispatchEvent(new Event('focus'))
  const link = await vi.waitFor(() => {
    const link = root.querySelector<HTMLAnchorElement>('a[href="https://assets.example/"]')
    expect(link).not.toBeNull()
    return link!
  })
  expect(link.textContent).toContain('跨窗资源')
  // 去除首尾空白后无匹配，清除搜索应恢复个人收藏和内置目录。
  const search = root.querySelector<HTMLInputElement>('input[type="search"]')!
  enter(search, ' missing-mirror ')
  await vi.waitFor(() => expect(document.body.textContent).toContain('没有匹配的网址。'))
  expect(root.querySelector('a[href="https://assets.example/"]')).toBeNull()
  await button(document, '清除搜索')
  expect(search.value).toBe('')
  const restored = root.querySelector<HTMLAnchorElement>('a[href="https://assets.example/"]')!
  restored.click()
  // 系统浏览器拒绝时仍保留站点卡片，用户可再次点击而不丢收藏。
  await vi.waitFor(() => expect(document.body.textContent).toContain('未能打开系统浏览器'))
  restored.click()
  expect(openWebLink.mock.calls).toEqual([['https://assets.example/'], ['https://assets.example/']])
})

test('读取收藏失败不影响内置目录；重试后显示已有收藏', async () => {
  const database = new IDBFactory()
  // I/O 故障只影响首轮读取，之后仍通过实际 IndexedDB 接口恢复。
  vi.spyOn(database, 'open').mockImplementationOnce(() => { throw new Error('收藏存储暂不可用') })
  const { root } = await mountSurface(WebsitesView, { path: '/websites', globals: { indexedDB: database } })
  await vi.waitFor(() => expect(document.body.textContent).toContain('无法读取收藏的网址。'))
  expect(root.querySelector('a[href="https://www.protondb.com/"]')).not.toBeNull()
  await accessBookmarks({ next: { name: '恢复后的收藏', url: 'https://storage.example' } })
  // 保留之前的目录，重新读取应增添个人条目而不是重载整个页面。
  await button(document, '重试')
  await vi.waitFor(() => expect(root.querySelector('a[href="https://storage.example/"]')?.textContent).toContain('恢复后的收藏'))
})
