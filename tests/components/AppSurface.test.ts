import { expect, onTestFinished, test, vi } from 'vitest'
import { nextTick } from 'vue'
import App from '@/App.vue'
import type { ResourceCheck } from '@/desktop/bridge'
import { usePreferencesStore } from '@/stores/preferences'
import { mountSurface } from './support/mount'

const missing: ResourceCheck = {
  // 宿主给出具体路径时，恢复弹窗和设置页都应显示同一个位置。
  missing: true, directory: '/mnt/ssmt4/resource', sources: [{ id: 'official', name: '官方' }],
  configuration: '/mnt/ssmt4/resource/resource/sources.toml', preview: null,
}

test('读取开始状态前后都不挂载业务页，直接访问与后续导航均回到欢迎页', async () => {
  const result = Promise.withResolvers<{ status: 'started', version: string }>()
  const resourceCheck = vi.fn()
  const list = vi.fn()
  const { root, router } = await mountSurface(App, {
    path: '/settings?section=general',
    globals: { ssmt4Desktop: { databaseReady: true, onboarding: () => result.promise, resourceMissing: true, resourceCheck, downloads: { list } } },
  })
  expect(root.querySelector('nav, .settings, .welcome')).toBeNull()
  // 就算宿主同时报告资源异常，引导也不能弹出跳转设置的业务入口。
  result.resolve({ status: 'started', version: '2.3.4' })
  await vi.waitFor(() => expect(router.currentRoute.value.fullPath).toBe('/'))
  await router.push('/downloads')
  expect(router.currentRoute.value.fullPath).toBe('/')
  // 等待真实的异步向导模块加载，再核对欢迎页的界面和宿主版本。
  await vi.dynamicImportSettled()
  await vi.waitFor(() => expect(root.querySelector('[role="dialog"][aria-modal="true"] .welcome')?.textContent).toContain('2.3.4'))
  expect(root.querySelector('nav, dialog, .settings')).toBeNull()
  expect(resourceCheck).not.toHaveBeenCalled()
  expect(list).not.toHaveBeenCalled()
})

test('在同一个向导内阅读协议与隐私，仍不能打开应用菜单', async () => {
  // 与开发桌面一致：宿主只返回「开始」，不提供协议确认或完成的写入入口。
  const { root, router } = await mountSurface(App, {
    globals: { ssmt4Desktop: { onboarding: async () => ({ status: 'started', version: '2.3.4' }) } },
  })
  const action = () => root.querySelector<HTMLButtonElement>('[role="dialog"] footer button')
  await vi.waitFor(() => expect(action()?.textContent).toBe('下一步'))
  action()!.click()
  // 「下一步」原按钮会消失，焦点须落到新正文，而不是掉到弹窗之外。
  await vi.waitFor(() => expect(document.activeElement?.getAttribute('aria-labelledby')).toBe('agreements-heading'))
  expect(root.querySelector('[aria-current="step"]')?.textContent).toBe('协议与隐私')
  expect(Array.from(root.querySelectorAll('thead th'), cell => cell.textContent)).toEqual(['文档名称', '说明', '版本', '操作'])
  expect(Array.from(root.querySelectorAll('tbody tr > :nth-child(3)'), cell => cell.textContent)).toEqual(['1.0.0', '1.0.0', '1.0.0', '1.0.0'])
  // 同意用户协议和了解隐私政策是两项独立选择；进入本页不代替用户勾选。
  const [terms, privacy] = root.querySelectorAll<HTMLInputElement>('fieldset input[type="checkbox"]')
  expect([terms!.checked, privacy!.checked]).toEqual([false, false])
  const next = () => root.querySelector<HTMLButtonElement>('.onboarding-actions .btn-primary')
  expect(next()?.disabled).toBe(true)
  terms!.click()
  await nextTick()
  expect([terms!.checked, privacy!.checked]).toEqual([true, false])
  expect(next()?.disabled).toBe(true)
  // 切到第 02 页只更换弹窗正文，不能改变宿主判定或通过深链进入菜单。
  await router.push('/settings')
  expect(router.currentRoute.value.fullPath).toBe('/')
  expect(root.querySelector('nav, .settings')).toBeNull()
  expect(action()?.textContent).toBe('上一步')
  action()!.click()
  // 返回时重用同一份宿主版本，确认退出的是文档页，而不是整个引导。
  await vi.waitFor(() => expect(root.querySelector('[aria-labelledby="welcome-overview"] dd')?.textContent).toBe('2.3.4'))
  action()!.click()
  // 确认在同一次向导内跨页保留，但不改变「开始」状态。
  await vi.waitFor(() => expect(Array.from(root.querySelectorAll<HTMLInputElement>('fieldset input[type="checkbox"]'), box => box.checked)).toEqual([true, false]))
})

test('两项确认后才进入第 03 步，阅读风险不完成引导，返回仍保留确认', async () => {
  const { root, router } = await mountSurface(App, {
    globals: { ssmt4Desktop: { onboarding: async () => ({ status: 'started', version: '2.3.4' }) } },
  })
  const next = () => root.querySelector<HTMLButtonElement>('.onboarding-actions .btn-primary')
  const back = () => root.querySelector<HTMLButtonElement>('.onboarding-actions button:not(.btn-primary)')
  await vi.waitFor(() => expect(next()?.textContent).toBe('下一步'))
  next()!.click()
  await nextTick()
  const [terms, privacy] = root.querySelectorAll<HTMLInputElement>('fieldset input[type="checkbox"]')
  privacy!.click()
  await nextTick()
  expect(next()?.disabled).toBe(true)
  terms!.click()
  await nextTick()
  expect(next()?.disabled).toBe(false)
  next()!.click()
  await vi.waitFor(() => expect(document.activeElement?.getAttribute('aria-labelledby')).toBe('risks-heading'))
  expect(root.querySelector('[aria-current="step"]')?.textContent).toBe('使用前须知')

  const riskCheckbox = () => root.querySelector<HTMLInputElement>('fieldset input[type="checkbox"]')
  expect(riskCheckbox()?.checked).toBe(false)
  expect(next()?.disabled).toBe(true)
  riskCheckbox()!.click()
  await nextTick()
  // 勾选须知只开放第 04 步，不代表完成或开放业务深链。
  expect(next()?.disabled).toBe(false)
  await router.push('/library')
  expect(router.currentRoute.value.fullPath).toBe('/')
  expect(root.querySelector('nav, .game-library')).toBeNull()
  back()!.click()
  await vi.waitFor(() => expect(next()?.disabled).toBe(false))
  next()!.click()
  await vi.waitFor(() => expect(riskCheckbox()?.checked).toBe(true))
})

test('数据库读失败时不能进入深链，通知可重试读取真实状态', async () => {
  const read = vi.fn().mockResolvedValueOnce({ error: 'database locked' }).mockResolvedValueOnce({ status: 'started', version: '2.0' })
  const { root, router } = await mountSurface(App, { path: '/library', globals: { ssmt4Desktop: { onboarding: read } } })
  const retry = await vi.waitFor(() => {
    const button = document.querySelector<HTMLButtonElement>('.el-notification button')
    expect(button?.textContent).toContain('重试')
    return button!
  })
  expect(root.querySelector('nav, .welcome, .game-library')).toBeNull()
  await router.push('/about')
  expect(router.currentRoute.value.fullPath).toBe('/')
  retry.click()
  await vi.waitFor(() => expect(root.querySelector('.welcome')?.textContent).toContain('2.0'))
})

test('仅收到开发库已完成回执才恢复下载订阅并保留启动深链', async () => {
  const result = Promise.withResolvers<{ status: 'completed', version: string }>()
  const list = vi.fn().mockResolvedValue({ value: { items: [], nextCursor: null, historyRevision: '1' } })
  const { root, router } = await mountSurface(App, {
    path: '/about', globals: { ssmt4Desktop: { databaseReady: true, onboarding: () => result.promise, downloads: { list } } },
  })
  expect(root.querySelector('nav, .welcome')).toBeNull()
  expect(list).not.toHaveBeenCalled()
  // 深链在等待时不挂载；只有真实完成回执才恢复主窗口任务监听。
  result.resolve({ status: 'completed', version: '2.0' })
  await vi.waitFor(() => expect(list.mock.calls).toEqual([['active', undefined], ['history']]))
  expect(root.querySelector('nav')).not.toBeNull()
  expect(router.currentRoute.value.fullPath).toBe('/about')
})

test('开发浏览器预览在没有桌面桥时保留欢迎页', async () => {
  // 独立开发页可以展示欢迎，但没有宿主回执就不能跳进业务页。
  vi.stubEnv('DEV', true)
  onTestFinished(() => { vi.unstubAllEnvs() })
  const { root, router } = await mountSurface(App, { path: '/downloads' })
  await vi.waitFor(() => expect(router.currentRoute.value.fullPath).toBe('/'))
  await vi.waitFor(() => expect(root.querySelector('.welcome')?.textContent).toContain('请在桌面端查看'))
  expect(root.querySelector('nav, #queue-title')).toBeNull()
})

test('启动资源复核后，恢复操作跳到正确设置子页而不是请求下载', async () => {
  const check = Promise.withResolvers<ResourceCheck>()
  const resourceCheck = vi.fn().mockReturnValueOnce(check.promise).mockResolvedValue(missing)
  const { root, router } = await mountSurface(App, {
    path: '/about', globals: { ssmt4Desktop: { resourceMissing: true, resourceCheck } },
  })
  expect(document.title).toBe('关于')
  expect(root.querySelector('dialog')).toBeNull()
  // 启动标记只是提示线索；等宿主当前目录回执后才显示实际恢复路径。
  check.resolve(missing)
  const dialog = await vi.waitFor(() => {
    const dialog = root.querySelector('dialog[open]')
    expect(dialog?.textContent).toContain(missing.directory)
    return dialog as HTMLDialogElement
  })
  // 链接只导航；真正的全量拉取需要在运维页面另行发起。
  dialog.querySelector<HTMLAnchorElement>('a')!.click()
  await vi.waitFor(() => expect(router.currentRoute.value.fullPath).toBe('/settings?section=resource-check'))
  await vi.waitFor(() => expect(root.querySelector('.resource-check')?.textContent).toContain(missing.directory))
  expect(dialog.open).toBe(false)
  expect(resourceCheck.mock.calls).toEqual([['read'], ['read']])
})

test('系统窗口控件变化和外观预览不打断顶层导航', async () => {
  const overlay = Object.assign(new EventTarget(), { visible: false })
  const previewTitlebarHeight = vi.fn()
  const { root, pinia, router } = await mountSurface(App, {
    path: '/about', globals: { ssmt4Desktop: {}, navigator: { windowControlsOverlay: overlay }, ssmt4Preferences: { previewTitlebarHeight } },
  })
  const titlebar = root.querySelector('.titlebar')!
  // 操作系统发出几何变化事件，前端不能只在初始化时读取一次。
  expect(titlebar.classList.contains('titlebar--native')).toBe(false)
  overlay.visible = true
  overlay.dispatchEvent(new Event('geometrychange'))
  await nextTick()
  expect(titlebar.classList.contains('titlebar--native')).toBe(true)

  // 标题栏拖动先更新渲染尺寸，同时通知宿主预览，不需切换当前页面。
  const preferences = usePreferencesStore(pinia)
  preferences.drafts.titlebarHeight = 56
  await nextTick()
  expect(root.querySelector<HTMLElement>('.app')!.style.getPropertyValue('--titlebar-height')).toBe('56px')
  expect(previewTitlebarHeight).toHaveBeenLastCalledWith(56)
  expect(router.currentRoute.value.name).toBe('about')

  // 从实际标题栏锚点进入设置，不直接设置当前页状态。
  titlebar.querySelector<HTMLAnchorElement>('a[href="/settings"]')!.click()
  await vi.waitFor(() => expect(router.currentRoute.value.name).toBe('settings'))
  const system = root.querySelector<HTMLButtonElement>('button[aria-controls="settings-menu-system"]')!
  system.click()
  await nextTick()
  expect(system.getAttribute('aria-expanded')).toBe('false')
  // 浏览器历史或外部深链接仍应展开目标分组，并把当前项对齐到系统信息。
  await router.push('/settings?section=system-info')
  await nextTick()
  expect(system.getAttribute('aria-expanded')).toBe('true')
  expect(root.querySelector('#settings-menu-system [aria-current="page"]')?.textContent).toContain('系统信息')
})

// 主窗口继续存活，恢复入口必须在一次真实导航后接受新的目录回执。
test('启动目录复核失败时保持恢复入口，并允许从设置读取恢复结果', async () => {
  const resourceCheck = vi.fn().mockRejectedValueOnce(new Error('临时断开'))
    .mockResolvedValueOnce({ ...missing, missing: false, directory: undefined })
  // 启动标记不能证明路径仍然存在；出错时不显示陈旧的路径。
  const { root } = await mountSurface(App, {
    path: '/about', globals: { ssmt4Desktop: { resourceMissing: true, resourceCheck } },
  })
  const dialog = await vi.waitFor(() => {
    const dialog = root.querySelector<HTMLDialogElement>('dialog[open]')
    expect(dialog?.textContent).toContain('资源目录丢失')
    return dialog!
  })
  expect(dialog.querySelector('code')).toBeNull()
  await vi.waitFor(() => expect(document.body.textContent).toContain('无法连接桌面更新服务。'))
  // 资源设置读到已经恢复的目录时，不让全局错误提醒再次出现。
  dialog.querySelector<HTMLAnchorElement>('a')!.click()
  await vi.waitFor(() => expect(root.querySelector('dialog')).toBeNull())
  expect(resourceCheck.mock.calls).toEqual([['read'], ['read']])
})

test('切换路由路径时归零顶层内容区滚动位置，同页查询切换保持当前位置', async () => {
  const { root, router } = await mountSurface(App, {
    path: '/library',
    globals: { ssmt4Desktop: { homeGames: async () => ({ ids: [], selected: null }), gameResources: { list: async () => [] } } },
  })
  const main = root.querySelector<HTMLElement>('.app__main')!
  main.scrollTop = 240
  // 同页查询参数变更不重置主内容区滚动，避免筛选或定位时跳回顶部。
  await router.push('/library?view=all')
  await nextTick()
  expect(main.scrollTop).toBe(240)
  // 离开当前路径进入另一页面时归零，避免沿用上一页的滚动位移。
  await router.push('/about')
  await nextTick()
  expect(main.scrollTop).toBe(0)
})
