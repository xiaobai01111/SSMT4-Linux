import { ElNotification } from 'element-plus'
import { createPinia, disposePinia } from 'pinia'
import { afterEach, beforeEach, expect, onTestFinished, test, vi } from 'vitest'
import { computed, createApp, h, nextTick, onBeforeUnmount, onMounted, ref, shallowRef, useTemplateRef } from 'vue'
import { translate } from '../../../src/shared/translate.ts'
import InstallerConfirmation from '@/components/downloads/InstallerConfirmation.vue'
import { useFeedbackNotice } from '@/composables/useFeedbackNotice'
import { useUiText } from '@/composables/useUiText'
import type { DownloadHistoryPage, DownloadPage, GameDownloadJob, InstallerDetails, ProtonReply } from '@/desktop/bridge'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

type Downloads = NonNullable<Window['ssmt4Desktop']>['downloads']
type InstallerBridge = Pick<Downloads, 'installerDetails' | 'confirmInstaller' | 'list'>
// 任务号与运行时键使用真实协议形状，能发现数字化 ID 或把路径误作选择的回归。
// 安装审批依赖这份任务快照，不能用没有关联任务的运行时列表替代。
const jobId = '9223372036854775806'
const runtime = { key: 'ab'.repeat(32), path: '/library/old/GE-Proton', name: 'GE-Proton' }
const currentJob: GameDownloadJob = {
  jobId, gameId: 'fixture-game', kind: 'game', name: 'Fixture Game', phase: 'awaiting_installer',
  received: 42, total: 42, bytesPerSecond: 0, etaSeconds: null, processedEntries: null, error: null,
}
const details: InstallerDetails = {
  jobId, gameId: currentJob.gameId, source: 'Fixture publisher', setup: '/staging/setup.exe', sha256: '12'.repeat(32),
  gameDir: '/games/fixture-game', prefix: '/prefix/fixture-game', windowsDir: 'G:\\Fixture Game',
  runtimes: [runtime], unavailable: null,
}
const t = (key: string) => translate('zh-CN', key)

beforeEach(() => {
  // 独立挂载没有 Nuxt 自动导入；补齐真实实现，包含下载账本渲染进度卡片用到的生命周期。
  const imports = { computed, onBeforeUnmount, onMounted, ref, shallowRef, useFeedbackNotice, useTemplateRef, useUiText }
  for (const [name, implementation] of Object.entries(imports)) vi.stubGlobal(name, implementation)
})
afterEach(() => vi.unstubAllGlobals())

function desktopDownloads() {
  let job = currentJob
  const installerDetails = vi.fn<Downloads['installerDetails']>()
  const confirm = vi.fn<Downloads['confirmInstaller']>()
  // 真实 Pinia 账本每轮查询活动列表和带世代的历史首屏，两者缺一不可。
  // 活动首屏含相同任务，模拟正常重读而不是缺失任务的逐项补查。
  function list(scope: 'active'): Promise<ProtonReply<DownloadPage>>
  function list(scope: 'history'): Promise<ProtonReply<DownloadHistoryPage>>
  async function list(scope: 'active' | 'history') {
    return scope === 'active'
      ? { value: { items: [job], nextCursor: null } }
      : { value: { items: [], nextCursor: null, historyRevision: '1' } }
  }
  const bridge: InstallerBridge = {
    installerDetails,
    async confirmInstaller(id: string, key: string) {
      const reply = await confirm(id, key)
      // 确认失败不改变队列；成功后重新读取时，宿主应返回更新过的活动任务。
      if (reply && 'value' in reply) job = reply.value
      return reply
    },
    list,
  }
  return { bridge, installerDetails, confirm }
}

function mountInstaller(bridge: InstallerBridge) {
  vi.stubGlobal('ssmt4Desktop', { downloads: bridge })
  const root = document.body.appendChild(document.createElement('div'))
  const pinia = createPinia()
  const store = useVersionJobsStore(pinia)
  const closed = vi.fn()
  const app = createApp(() => h(InstallerConfirmation, { jobId, onClosed: closed })).use(pinia)
  onTestFinished(async () => {
    // 停止实际商店的焦点订阅和轮询计时，避免跨用例操作桌面桥。
    store.stop()
    app.unmount()
    document.body.removeChild(root)
    disposePinia(pinia)
    ElNotification.closeAll()
    await vi.waitFor(() => expect(document.querySelector('[role="alert"]')).toBeNull())
  })
  // 恢复通常由根窗口执行；只有实际商店恢复宿主连接后，确认才会写入桌面桥。
  // 先启动恢复再打开弹窗，保留用户从已启动的下载队列进入审批的顺序。
  store.restore()
  app.mount(root)
  const dialog = root.querySelector('dialog')!
  return { dialog, run: button(dialog, 'download.installer.run')!, closed }
}

function button(scope: ParentNode, key: string) {
  return [...scope.querySelectorAll('button')].find(element => element.textContent?.trim() === t(key))
}

function reviewed(dialog: HTMLDialogElement) {
  return vi.waitFor(() => {
    const select = dialog.querySelector('select')
    expect(select).not.toBeNull()
    return select!
  })
}

async function choose(select: HTMLSelectElement, key: string) {
  // 选择原生 option 的值后发出 change，不能绕过 Vue 的 v-model。
  select.value = key
  select.dispatchEvent(new Event('change', { bubbles: true }))
  await nextTick()
}

test('仅在详情声明 C: 入口时才提示可保留默认位置', async () => {
  const host = desktopDownloads()
  const windowsPrefixEntry = 'C:\\Program Files\\Fixture Game\\Game.exe'
  host.installerDetails.mockResolvedValue({ value: { ...details, windowsPrefixEntry } })
  const { dialog } = mountInstaller(host.bridge)
  await reviewed(dialog)
  const destination = dialog.querySelector('.destination')!
  expect([...destination.querySelectorAll('strong')].map(item => item.textContent)).toEqual([
    t('download.installer.destinationPrefix'), t('download.installer.destinationAlternative'),
  ])
  expect([...destination.querySelectorAll('code')].map(item => item.textContent)).toEqual([windowsPrefixEntry, details.windowsDir])
})

test('详情读取可重试；没有图形会话时即使列有运行时也不能确认', async () => {
  const host = desktopDownloads()
  host.installerDetails.mockResolvedValueOnce({ error: '读取超时', errorCode: 'DOWNLOAD_TIMEOUT', operationId: 'cafe-1-2' })
  // 图形会话不可用和运行时缺失是不同限制；此处保留一个可显示的运行时。
  host.installerDetails.mockResolvedValueOnce({ value: { ...details, unavailable: 'no display', unavailableCode: 'DOWNLOAD_NO_GRAPHICAL_SESSION' } })
  const { dialog, run } = mountInstaller(host.bridge)
  // 使用可操作的通知按钮重查，错误和不可用状态都由真实详情读取驱动。
  // 固定诊断号既保留排查线索，也不依赖浏览器环境生成编号。
  const retry = await vi.waitFor(() => {
    const alert = document.querySelector('[role="alert"]')
    expect(alert?.textContent).toContain(`${t('download.failure.timeout')} [诊断 cafe-1-2]`)
    return button(alert!, 'download.action.retry')!
  })
  expect(dialog.open).toBe(true)
  expect(run.disabled).toBe(true)
  retry.click()
  const select = await reviewed(dialog)
  const destination = dialog.querySelector('.destination')!
  expect(destination.querySelector('strong')?.textContent).toBe(t('download.installer.destination'))
  expect([...destination.querySelectorAll('code')].map(item => item.textContent)).toEqual([details.windowsDir])
  expect(select.disabled).toBe(true)
  expect(select.options[1]?.value).toBe(runtime.key)
  expect(run.disabled).toBe(true)
  run.click()
  expect(host.confirm).not.toHaveBeenCalled()
  expect(host.installerDetails.mock.calls).toEqual([[jobId], [jobId]])
  await vi.waitFor(() => expect(document.body.textContent).toContain(t('download.installer.noGraphicalSession')))
})

test('确认失败保留选择，重查后必须明确选择新的不透明键才能运行', async () => {
  const host = desktopDownloads()
  const response = Promise.withResolvers<ProtonReply<GameDownloadJob>>()
  const rereview = Promise.withResolvers<ProtonReply<InstallerDetails>>()
  const updated = { ...runtime, key: 'cd'.repeat(32), path: '/library/new/GE-Proton' }
  host.installerDetails.mockResolvedValueOnce({ value: details }).mockReturnValueOnce(rereview.promise)
  host.confirm.mockReturnValueOnce(response.promise).mockResolvedValueOnce({ value: { ...currentJob, phase: 'running_installer' } })
  const { dialog, run, closed } = mountInstaller(host.bridge)
  const original = await reviewed(dialog)
  await choose(original, runtime.key)
  run.click()
  await nextTick()
  // 提交在途时不能再运行一次；失败仍留在同一对话框内，保留刚才明确选过的键。
  expect(run.disabled).toBe(true)
  expect(host.confirm).toHaveBeenCalledExactlyOnceWith(jobId, runtime.key)
  // 宿主代码决定展示的提示，不应该依赖宿主返回的原始语言。
  response.resolve({ error: '运行时已变化', errorCode: 'DOWNLOAD_RUNTIME_UNAVAILABLE', operationId: 'cafe-1-2' })
  const retry = await vi.waitFor(() => {
    const control = button(dialog, 'download.action.retry')
    expect(control?.disabled).toBe(false)
    return control!
  })
  expect(dialog.open).toBe(true)
  expect(original.value).toBe(runtime.key)
  expect(run.disabled).toBe(false)
  expect(document.body.textContent).toContain(t('download.installer.runtimeUnavailable'))

  retry.click()
  await nextTick()
  // 新详情尚未到达，先从界面撤销过期选项，不能继续沿用旧键。
  expect(dialog.querySelector('select')).toBeNull()
  expect(dialog.querySelector('[role="status"]')?.textContent).toBe(t('download.installer.loading'))
  expect(run.disabled).toBe(true)
  rereview.resolve({ value: { ...details, runtimes: [updated] } })
  const refreshed = await reviewed(dialog)
  // 显示名称未变但宿主键已换，不能按名称自动恢复选择。
  expect(refreshed.value).toBe('')
  expect(refreshed.options[1]?.textContent).toContain(updated.path)
  expect(run.disabled).toBe(true)
  run.click()
  expect(host.confirm).toHaveBeenCalledTimes(1)
  await choose(refreshed, updated.key)
  run.click()
  await vi.waitFor(() => expect(dialog.open).toBe(false))
  // 父级依赖原生关闭事件清理弹窗；仅成功提交并不能证明弹窗已经关闭。
  expect(closed).toHaveBeenCalledOnce()
  // 精确比较参数，确保可见的路径、文件和目标盘没有随确认命令送回。
  expect(host.confirm.mock.calls).toEqual([[jobId, runtime.key], [jobId, updated.key]])
})
