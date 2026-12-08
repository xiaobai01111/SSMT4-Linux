import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import GameLibraryView from '../../../src/views/GameLibraryView.vue'
import type { GameResource, HomeGames, IpcFailure } from '../../../src/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, notice, resource, t } from './fixtures'

const atlas = { ...resource(), hasBackground: true }
const boreal = resource('boreal', 'Boreal')
const cover = 'data:image/png;base64,QQ=='
const original = 'data:image/png;base64,Qg=='
const icon = 'data:image/png;base64,Sw=='

test('游戏库选中及移除后的按压状态以宿主回执为准，并回退失效封面', async () => {
  const homeGames = vi.fn<(...args: [] | ['select' | 'remove', string]) => Promise<HomeGames | IpcFailure>>()
    .mockResolvedValue({ ids: ['atlas'], selected: 'atlas' })
  const { root } = await mountSurface(GameLibraryView, { path: '/library', globals: { ssmt4Desktop: {
    homeGames, gameResources: { list: async () => [atlas, boreal], artwork: async (id: string, role: string) =>
      id === 'atlas' ? (role === 'background' ? original : icon) : null },
    gameProfiles: { read: async (id: string) => ({ value: id === 'atlas' ? { info: { displayName: 'Prime Atlas', cover } } : null }) },
  } } })
  // 优先使用已保存显示名并保留正确的可访问选中状态。
  const getSelect = (name: string) => root.querySelector<HTMLButtonElement>(`button[aria-label="${t('game.library.selectNamed', { name })}"]`)
  const first = await vi.waitFor(() => {
    const current = getSelect('Prime Atlas')
    expect(current?.getAttribute('aria-pressed')).toBe('true')
    return current!
  })
  // 等待保存封面和登记图标都显示后再模拟解码失败，避免把仍在读图当作回退。
  const card = first.closest('li')!
  await vi.waitFor(() => {
    expect(root.querySelector('.library-cover')?.getAttribute('src')).toBe(cover)
    expect(card.querySelector('.banner img')?.getAttribute('src')).toBe(cover)
    expect(card.querySelector('.game-icon img')?.getAttribute('src')).toBe(icon)
  })
  root.querySelector('.library-cover')!.dispatchEvent(new Event('error'))
  card.querySelector('.banner img')!.dispatchEvent(new Event('error'))
  card.querySelector('.game-icon img')!.dispatchEvent(new Event('error'))
  await nextTick()
  expect(root.querySelector('.library-cover')?.getAttribute('src')).toBe(original)
  expect(card.querySelector('.banner img')?.getAttribute('src')).toBe(original)
  expect(card.querySelector('.game-icon')?.textContent?.trim()).toBe('P')

  // 拒绝写盘保留旧工作区，只有宿主成功回执才改变 Dock。
  const other = getSelect('Boreal')!
  homeGames.mockResolvedValueOnce({ error: 'read-only dock', errorCode: 'CONFIG_READ_ONLY', operationId: 'cafe-1-2' })
  other.click()
  await notice(`${t('configSave.readOnly')} [诊断 cafe-1-2]`)
  expect(first.getAttribute('aria-pressed')).toBe('true')
  expect(other.getAttribute('aria-pressed')).toBe('false')
  expect(homeGames.mock.calls).toEqual([[], ['select', 'boreal']])
  homeGames.mockResolvedValueOnce({ ids: ['atlas', 'boreal'], selected: 'boreal' })
  other.click()
  await vi.waitFor(() => expect(other.getAttribute('aria-pressed')).toBe('true'))
  expect(homeGames).toHaveBeenLastCalledWith('select', 'boreal')
  // 当前卡片不会再次写盘；移除其他卡片也不应改变当前工作区。
  other.click()
  expect(homeGames).toHaveBeenCalledTimes(3)
  // 移除按钮属于卡片本身；不应顺带触发整张卡片的选择。
  const remove = card.querySelector<HTMLButtonElement>('button.remove')!
  homeGames.mockResolvedValueOnce({ ids: ['boreal'], selected: 'boreal' })
  remove.click()
  await vi.waitFor(() => expect(card.querySelector('button.remove')).toBeNull())
  expect(homeGames).toHaveBeenLastCalledWith('remove', 'atlas')
  expect(other.getAttribute('aria-pressed')).toBe('true')
})

test('Dock 发布后从只读快照更新所选游戏，并保留持久化警告', async () => {
  const homeGames = vi.fn<(...args: [] | ['select' | 'remove', string]) => Promise<HomeGames | IpcFailure>>()
    .mockResolvedValueOnce({ ids: ['atlas'], selected: 'atlas' })
    .mockResolvedValueOnce({ error: '发布后无法同步目录', errorCode: 'CONFIG_PUBLISHED_UNSYNCED', operationId: 'aa-42-01' })
    // 读回包含另一窗口的变更；不能用点击时仅有 Atlas 的列表推断结果。
    .mockResolvedValueOnce({ ids: ['atlas', 'boreal'], selected: 'boreal' })
  const { root } = await mountSurface(GameLibraryView, { path: '/library', globals: { ssmt4Desktop: {
    homeGames, gameResources: { list: async () => [atlas, boreal], artwork: async () => null },
  } } })
  const select = await vi.waitFor(() => {
    const control = root.querySelector<HTMLButtonElement>(`button[aria-label="${t('game.library.selectNamed', { name: 'Boreal' })}"]`)
    expect(control).not.toBeNull()
    return control!
  })
  select.click()
  await notice(`${t('configSave.unsynced')} [诊断 aa-42-01]`)
  // 按压状态来自复读，后续调用只能查询，不能重放选择指令。
  expect(select.getAttribute('aria-pressed')).toBe('true')
  expect(homeGames.mock.calls).toEqual([[], ['select', 'boreal'], []])
})

test('初次读取与空库是不同状态，刷新失败可从通知重试', async () => {
  // 目录读取未返回之前，空列表只是尚未加载。
  const initial = Promise.withResolvers<GameResource[]>()
  const list = vi.fn<() => Promise<GameResource[] | IpcFailure>>()
    .mockReturnValueOnce(initial.promise)
    .mockResolvedValueOnce({ error: 'private catalog error' })
    .mockResolvedValue([])
  const { root } = await mountSurface(GameLibraryView, { path: '/library', globals: { ssmt4Desktop: {
    homeGames: async () => ({ ids: [], selected: null }), gameResources: { list },
  } } })
  const refresh = button(root, 'game.library.refresh')
  expect(refresh.disabled).toBe(true)
  expect(root.querySelector('[role="status"]')?.textContent).toContain(t('game.common.loading'))
  // 空库给出可执行的资源入口，不把查询故障当作资源已移除。
  initial.resolve([])
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.library.empty')))
  expect(root.querySelector('a')?.getAttribute('href')).toBe('/settings?section=resource-check')
  refresh.click()
  // 刷新失败后的重试发起新的实际读取，不使用旧的缓存作为成功回执。
  const failed = await notice(t('game.library.readFailed'))
  button(failed, 'game.common.retry').click()
  await nextTick()
  await vi.waitFor(() => expect(root.textContent).toContain(t('game.library.empty')))
  expect(list).toHaveBeenCalledTimes(3)
})

test('网页游戏库告知需要桌面登记，不显示无效刷新入口', async () => {
  // 浏览器没有宿主登记，刷新按钮不应成为死入口。
  const { root } = await mountSurface(GameLibraryView, { path: '/library' })
  await notice(t('game.library.desktopOnly'))
  expect(root.querySelector('button')).toBeNull()
  expect(root.querySelector('.library-grid')).toBeNull()
})
