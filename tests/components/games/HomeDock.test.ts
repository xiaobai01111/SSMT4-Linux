import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import HomeView from '../../../src/views/HomeView.vue'
import type { HomeGames } from '../../../src/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, installStatus, resource, t } from './fixtures'

test('Dock 保持登记顺序、跟随当前工作区并支持移除与退出', async () => {
  const first = resource(), second = resource('boreal', 'Boreal')
  const homeGames = vi.fn<(...args: [] | ['select' | 'remove', string]) => Promise<HomeGames>>()
    .mockResolvedValue({ ids: ['atlas', 'boreal'], selected: 'atlas' })
  const quit = vi.fn()
  const { root } = await mountSurface(HomeView, { globals: { ssmt4Desktop: {
    homeGames, quit, gameResources: { list: async () => [second, first], artwork: async () => null },
    gameProfiles: { read: async () => ({ value: null }), session: async () => ({ value: { phase: 'idle' } }) },
    downloads: { gameStatus: async (gameId: string) => ({ value: installStatus({ gameId }) }) },
  } } })
  const dock = await vi.waitFor(() => {
    const pins = root.querySelector<HTMLElement>('.launch-bar__pins')
    expect(pins).not.toBeNull()
    return pins!
  })
  // 资源列表与 Dock 排列不同，以已保存的 Dock 顺序为准。
  expect([...dock.querySelectorAll('button')].map(el => el.getAttribute('aria-label'))).toEqual(['Atlas', 'Boreal'])
  expect(button(dock, 'Atlas').getAttribute('aria-pressed')).toBe('true')
  // Dock 的添加入口与菜单链接必须指向实际注册的独立页面。
  expect(root.querySelector(`a[aria-label="${t('game.home.addGame')}"]`)?.getAttribute('href')).toBe('/library')
  expect(root.querySelector('#game-menu a')?.getAttribute('href')).toBe('/about')

  // happy-dom 不做布局；只提供尺寸，滚轮事件和边缘状态由实际 Dock 处理。
  Object.defineProperties(dock, { scrollWidth: { value: 300 }, clientWidth: { value: 100 } })
  const quiet = new WheelEvent('wheel', { cancelable: true })
  dock.dispatchEvent(quiet)
  expect(quiet.defaultPrevented).toBe(false)
  const wheel = new WheelEvent('wheel', { deltaY: 35, cancelable: true })
  const scrollBefore = dock.scrollLeft
  dock.dispatchEvent(wheel)
  expect(wheel.defaultPrevented).toBe(true)
  expect(dock.scrollLeft).toBe(scrollBefore + 35)
  // 触控板在横向位移更大时不能改用垂直分量。
  dock.dispatchEvent(new WheelEvent('wheel', { deltaX: -15, deltaY: 2, cancelable: true }))
  expect(dock.scrollLeft).toBe(scrollBefore + 20)
  dock.scrollLeft = 60
  dock.dispatchEvent(new Event('scroll'))
  await nextTick()
  expect(dock.classList.contains('launch-bar__pins--fade-left')).toBe(true)
  expect(dock.classList.contains('launch-bar__pins--fade-right')).toBe(true)

  // 手动选择一侧溢出的工作区只滚动 Dock，不移动页面其他内容。
  vi.spyOn(dock, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 100, 40))
  vi.spyOn(button(dock, 'Boreal'), 'getBoundingClientRect').mockReturnValue(new DOMRect(105, 0, 35, 40))
  const scroll = vi.spyOn(dock, 'scrollTo')
  homeGames.mockResolvedValueOnce({ ids: ['atlas', 'boreal'], selected: 'boreal' })
  button(dock, 'Boreal').click()
  await vi.waitFor(() => expect(button(dock, 'Boreal').getAttribute('aria-pressed')).toBe('true'))
  expect(homeGames).toHaveBeenLastCalledWith('select', 'boreal')
  await vi.waitFor(() => expect(scroll).toHaveBeenCalledWith({ left: 116, behavior: 'smooth' }))
  // happy-dom 尚无 Popover 原生接口；宿主菜单关闭与业务命令分别验证。
  const menu = root.querySelector('#game-menu')!, hidePopover = vi.fn()
  Object.defineProperty(menu, 'hidePopover', { value: hidePopover })
  homeGames.mockResolvedValueOnce({ ids: ['atlas'], selected: 'atlas' })
  button(menu, 'game.home.remove').click()
  await vi.waitFor(() => expect(dock.querySelectorAll('button')).toHaveLength(1))
  expect(homeGames).toHaveBeenLastCalledWith('remove', 'boreal')
  expect(button(dock, 'Atlas').getAttribute('aria-pressed')).toBe('true')
  // 最后一个游戏移除后，Dock 和该游戏的菜单入口都应消失。
  homeGames.mockResolvedValueOnce({ ids: [], selected: null })
  button(menu, 'game.home.remove').click()
  await vi.waitFor(() => expect(root.querySelector('.launch-bar__pins')).toBeNull())
  expect([...menu.querySelectorAll('button')].map(el => el.textContent?.trim())).toEqual([t('game.home.quit')])
  expect(homeGames).toHaveBeenLastCalledWith('remove', 'atlas')
  button(menu, 'game.home.quit').click()
  expect(hidePopover).toHaveBeenCalledTimes(3)
  expect(quit).toHaveBeenCalledOnce()
})
