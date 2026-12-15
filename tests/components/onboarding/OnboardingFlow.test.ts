import { expect, test, vi } from 'vitest'
import { h, nextTick, ref } from 'vue'
import App from '@/App.vue'
import ExperienceStep from '@/components/onboarding/ExperienceStep.vue'
import type { IpcFailure, OnboardingSnapshot } from '@/desktop/bridge'
import { defaults } from '@/desktop/preferences'
import { mountSurface } from '../support/mount'
import { button, failure, t } from '../settings/fixtures'

// 迁移目的地不等于生效位置，报告必须同时保留路径和待办。
const version = '2.3.4'
const data = '/work/.SSMT4-Linux'
const resource = '/work/resource'
const original = { data, config: `${data}/config`, logs: `${data}/logs` }
const target = '/other/launcher'
// 修改写盘开关后，其余日志留存字段必须原样交给宿主。
const logPolicy = {
  enabled: true, compress: false, rawGameCapture: true, maxFileMiB: 20, maxFileAgeSeconds: 0,
  maxSessionMiB: 0, maxTotalMiB: 512, maxFiles: 0, maxDays: 0,
}

function makeDesktop() {
  // 第一次返回未完成态，第二次等待提交；两种期间都不能解锁路由。
  const startupReport = Promise.withResolvers<OnboardingSnapshot | IpcFailure>()
  const completeOnboarding = vi.fn().mockResolvedValueOnce({ status: 'started', version }).mockReturnValueOnce(startupReport.promise)
  const state = { active: original, next: original, pending: false, overrides: { data: null, config: null }, error: null }
  const storage = vi.fn().mockResolvedValueOnce({ state }).mockResolvedValueOnce({ state: {
    ...state, pending: true, next: { ...original, data: target, config: `${target}/config` }, overrides: { ...state.overrides, data: target },
  } })
  const dependencies = Promise.withResolvers<{ umu: string }>()
  const desktop = {
    onboarding: async () => ({ status: 'started', version }), completeOnboarding, storage,
    // 主机信息失败不会把可核验的单项依赖变成缺失。
    systemInfo: async () => null, systemDependencies: vi.fn().mockReturnValueOnce(dependencies.promise).mockResolvedValue({ umu: 'unavailable' }),
    resourceCheck: vi.fn().mockResolvedValue({ directory: resource, sources: [{ id: 'worktree', name: '本地资源工作树' }], preview: null }),
    versions: { local: async () => ({ value: { versions: [], directory: `${data}/Proton`, warnings: [] } }), remote: vi.fn() },
    versionCheck: vi.fn().mockResolvedValue({ report: { worktree: true, recommendedIndex: 0, sources: [{ release: { status: 'current' } }] } }),
    downloads: { list: vi.fn().mockResolvedValue({ value: { items: [], nextCursor: null, historyRevision: '1' } }) },
  }
  return { desktop, dependencies, startupReport }
}

async function reachEnvironment(root: HTMLElement, advance: () => Promise<void>) {
  // 通过可见表单确认；未确认时脚注不能推进页码。
  await advance()
  for (const input of root.querySelectorAll<HTMLInputElement>('.wizard-page fieldset input[type=checkbox]')) input.click()
  await advance()
  root.querySelector<HTMLInputElement>('.wizard-page fieldset input[type=checkbox]')!.click()
  await advance()
}

function wizardNavigation(root: HTMLElement) {
  const next = () => root.querySelector<HTMLButtonElement>('.onboarding-actions .btn-primary')!
  // 等待当前页面完成读取或保存，再用用户可见的底栏推进。
  const advance = async () => {
    await nextTick()
    await vi.waitFor(() => expect(next()?.disabled).toBe(false))
    next().click()
    await nextTick()
  }
  return { next, advance }
}

test('完成前保留真实检测和延期结果，保存失败不放行；收到提交回执才加载菜单', async () => {
  const fixture = makeDesktop()
  const { desktop, dependencies, startupReport } = fixture
  const setStoragePolicy = vi.fn(async next => next)
  const set = vi.fn(async (key, value) => ({ ...defaults, [key]: value }))
  const { root, router } = await mountSurface(App, {
    path: '/settings', globals: {
      ssmt4Desktop: desktop, ssmt4Preferences: { set, read: async () => defaults, previewTitlebarHeight: vi.fn() },
      ssmt4Diagnostics: { storagePolicy: async () => logPolicy, setStoragePolicy },
    },
  })
  const { next, advance } = wizardNavigation(root)
  const button = (label: string) => Array.from(root.querySelectorAll('button')).find(node => node.textContent?.trim() === label)!
  await reachEnvironment(root, advance)
  await vi.waitFor(() => expect(next().disabled).toBe(true))
  // 一路探测尚未有结果时，不应提前展示成功或让用户跳过去。
  button('开始检测').click()
  expect(next().disabled).toBe(true)
  dependencies.resolve({ umu: 'unavailable' })
  await vi.waitFor(() => expect(root.textContent).toContain('已取得部分结果'))

  await advance()
  // 配置磁盘后仍应明确显示本次活动目录和下次迁移的区别。
  await vi.waitFor(() => expect(root.querySelector('#setup-games')?.parentElement?.textContent).toContain(`${data}/Game`))
  button('更改位置').click()
  await vi.waitFor(() => expect(root.querySelector('#storage-pending')).not.toBeNull())
  await advance()
  await vi.waitFor(() => expect(root.querySelector('#runtime-heading')).not.toBeNull())
  // 「稍后配置」不应隐含远程检查或默认选择下载。
  button('稍后配置').click()
  await advance()
  await vi.waitFor(() => expect(root.querySelector<HTMLInputElement>('#setup-logs')?.checked).toBe(true))
  root.querySelector<HTMLInputElement>('#setup-logs')!.click()
  root.querySelector<HTMLInputElement>('#setup-update')!.click()
  await advance()

  // Alpha 风险必须单独接受，不能随上一步的偏好确认一起跳过。
  expect(root.querySelector('.compact-step')?.textContent).toContain('第 8 / 9 步')
  expect(next().textContent?.trim()).toBe(t('onboarding.alpha.accept'))
  button(t('onboarding.alpha.document.read')).click()
  const notice = await vi.waitFor(() => {
    const dialog = document.querySelector('.onboarding-document')
    expect(dialog?.querySelector('.el-dialog__title')?.textContent).toBe(t('onboarding.alpha.document.title'))
    return dialog!
  })
  expect(notice.textContent).toContain('存档、前缀与备份')
  expect(notice.textContent).toContain('游戏账号、反作弊与在线服务')
  // 关闭文档只返回风险确认页，不应被当作同意或拒绝。
  notice.querySelector<HTMLButtonElement>('.el-dialog__headerbtn')!.click()
  await vi.waitFor(() => expect(document.querySelector('.onboarding-document')).toBeNull())
  expect(root.querySelector('#alpha-heading')).not.toBeNull()
  expect(desktop.completeOnboarding).not.toHaveBeenCalled()
  await advance()
  expect(root.querySelector('.compact-step')?.textContent).toContain('第 9 / 9 步')

  // 初始化报告包含延期与迁移，而不是统一标为“已就绪”。
  await vi.waitFor(() => expect(root.querySelector('#setup-report')).not.toBeNull())
  expect(root.querySelector('.report')?.textContent).toContain(resource)
  expect(root.querySelector('.report')?.textContent).toContain('稍后配置')
  expect(root.querySelector('.report + aside')?.textContent).toContain(target)
  expect(setStoragePolicy).toHaveBeenCalledWith({ ...logPolicy, enabled: false })
  expect(desktop.versions.remote).not.toHaveBeenCalled()
  expect(desktop.versionCheck).not.toHaveBeenCalled()

  // 第一次完成请求收到了 started 回执，证明不能仅凭请求成功解锁。
  await advance()
  await vi.waitFor(() => expect(root.textContent).toContain('未能确认初始化已保存'))
  await advance()
  // 延迟提交期间仍可以尝试手输深链，菜单订阅不能先启动。
  await vi.waitFor(() => expect(next().disabled).toBe(true))
  await router.push('/library')
  expect(router.currentRoute.value.fullPath).toBe('/')
  expect(root.querySelector('nav')).toBeNull()
  expect(desktop.downloads.list).not.toHaveBeenCalled()
  startupReport.resolve({ status: 'completed', version })
  // 启动版本检查只在回执解锁后执行，且不会因此重复提交引导。
  await vi.waitFor(() => expect(root.querySelector('nav')).not.toBeNull())
  expect(root.querySelector('.onboarding-dialog')).toBeNull()
  expect(desktop.versionCheck.mock.calls).toEqual([['check']])
  expect(desktop.completeOnboarding).toHaveBeenCalledTimes(2)
})

test('拒绝 Alpha 风险请求退出，不保存初始化或解锁业务页面', async () => {
  const declineOnboarding = vi.fn()
  const completeOnboarding = vi.fn(async () => ({ status: 'completed', version }))
  const { root, router } = await mountSurface(App, {
    globals: { ssmt4Desktop: {
      onboarding: async () => ({ status: 'started', version }), declineOnboarding, completeOnboarding,
    } },
  })
  const { advance } = wizardNavigation(root)
  await reachEnvironment(root, advance)
  await advance()
  await advance()
  button(root, 'onboarding.runtime.later').click()
  await advance()
  await advance()

  button(root, 'onboarding.alpha.decline').click()
  // 发出退出信号后主动尝试打开深链，检查等待退出期间也不会放行。
  await router.push('/library')
  expect(declineOnboarding).toHaveBeenCalledOnce()
  expect(completeOnboarding).not.toHaveBeenCalled()
  expect(router.currentRoute.value.fullPath).toBe('/')
  expect(root.querySelector('#setup-report')).toBeNull()
})

test('向导不把已发布但未能读回的日志设置报告为关闭', async () => {
  const enabled = ref<boolean>()
  const busy = ref(false)
  // 第一次读确认已开启，发布后读失败，显式重试才确认新状态。
  const storagePolicy = vi.fn().mockResolvedValueOnce(logPolicy).mockResolvedValueOnce(failure('无法重读'))
    .mockResolvedValueOnce({ ...logPolicy, enabled: false })
  const setStoragePolicy = vi.fn().mockResolvedValue({ ...failure('发布后目录同步失败'), errorCode: 'CONFIG_PUBLISHED_UNSYNCED' })
  const { root } = await mountSurface(() => h(ExperienceStep, {
    logEnabled: enabled.value, 'onUpdate:logEnabled': (value: boolean | undefined) => { enabled.value = value },
    busy: busy.value, 'onUpdate:busy': (value: boolean) => { busy.value = value },
  }), { globals: { ssmt4Diagnostics: { storagePolicy, setStoragePolicy } } })
  const toggle = root.querySelector<HTMLInputElement>('#setup-logs')!
  await vi.waitFor(() => expect(toggle.checked).toBe(true))
  toggle.click()
  // 三态控件表达未知，不能用普通关闭态代替尚未确认的宿主状态。
  await vi.waitFor(() => expect(toggle.indeterminate).toBe(true))
  expect(toggle.disabled).toBe(true)
  expect(enabled.value).toBeUndefined()
  expect(root.textContent).toContain(t('configSave.unsynced'))
  expect(root.textContent).toContain(t('configSave.unconfirmed'))
  button(root, 'configSave.readCurrent').click()
  await vi.waitFor(() => expect(toggle.disabled).toBe(false))
  expect(toggle.indeterminate).toBe(false)
  expect(enabled.value).toBe(false)
  expect(setStoragePolicy).toHaveBeenCalledExactlyOnceWith({ ...logPolicy, enabled: false })
  expect(storagePolicy.mock.calls).toEqual([[], [], []])
})

test('向导的只读日志设置拒绝保留原开关，明确提示且不重读', async () => {
  const enabled = ref<boolean>()
  const busy = ref(false)
  const storagePolicy = vi.fn().mockResolvedValue(logPolicy)
  const problem = failure('native log refusal')
  const setStoragePolicy = vi.fn().mockResolvedValue({ ...problem, errorCode: 'CONFIG_READ_ONLY' })
  const { root } = await mountSurface(() => h(ExperienceStep, {
    logEnabled: enabled.value, 'onUpdate:logEnabled': (value: boolean | undefined) => { enabled.value = value },
    busy: busy.value, 'onUpdate:busy': (value: boolean) => { busy.value = value },
  }), { globals: { ssmt4Diagnostics: { storagePolicy, setStoragePolicy } } })
  const toggle = root.querySelector<HTMLInputElement>('#setup-logs')!
  await vi.waitFor(() => expect(toggle.checked).toBe(true))
  toggle.click()
  await vi.waitFor(() => expect(root.textContent).toContain(`${t('configSave.readOnly')} [诊断 ${problem.operationId}]`))
  // 只读拒绝并未发布，向导上报的仍是旧值，不应进入等待复读的第三态。
  expect(toggle.checked).toBe(true)
  expect(enabled.value).toBe(true)
  expect(toggle.indeterminate).toBe(false)
  expect(setStoragePolicy).toHaveBeenCalledExactlyOnceWith({ ...logPolicy, enabled: false })
  expect(storagePolicy).toHaveBeenCalledOnce()
})
