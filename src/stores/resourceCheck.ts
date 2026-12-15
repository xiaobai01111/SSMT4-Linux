import { defineStore } from 'pinia'
import { nextTick, reactive, ref } from 'vue'
import { resourceErrorKey, useMissingResourceDirectory } from '@/composables/settings/useMissingResourceDirectory'
import { useUiText } from '@/composables/useUiText'
import { handledFailure } from '@/diagnostics/operations'
import type { ResourceAction, ResourceCheck, ResourceProgress } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'

function transfersResources(action: ResourceAction): action is 'apply' | 'restore' {
  return action === 'apply' || action === 'restore'
}

const actionTitle = { read: 'resource.title', check: 'resource.title', edit: 'resource.title', apply: 'resource.apply', restore: 'resource.restore' } as const

// 优先报告实际变更；仅在主动检测未返回候选时才提示没有可用来源。
function resourceOutcome(action: ResourceAction, result: ResourceCheck): ['success' | 'info' | 'warning', string] {
  if (result.changed) return ['success', result.restartRequired ? 'resource.updatedRestart' : 'resource.updated']
  if (result.preview?.available) return ['info', 'resource.updateAvailable']
  if (action === 'check' && !result.preview) return ['warning', 'resource.noSources']
  return ['info', 'resource.upToDate']
}

// 每个窗口共享当前操作，返回设置页时直接显示仍在进行的更新。
export const useResourceCheckStore = defineStore('resource-check', () => {
  const t = useUiText()
  const state = ref<ResourceCheck>()
  const { observe } = useMissingResourceDirectory()
  const selected = ref('')
  const active = ref<ResourceAction>()
  const readFailure = ref('')
  const comparison = ref<ResourceCheck['preview']>(null)
  const finished = reactive(new Map<string, string | null>())
  const total = ref<number>()
  const current = ref('')

  function resetProgress() {
    // 同一项可在下一轮重试，旧计数和失败位置只属于上一轮。
    total.value = undefined
    current.value = ''
    finished.clear()
  }

  function progress(item: ResourceProgress) {
    if ('total' in item) total.value = item.total
    else if ('current' in item) current.value = item.current
    else {
      // 进度按资源名合并；失败项的空版本也要占一项，最终仍等登记回执。
      finished.set(item.finished, item.version)
      current.value = ''
    }
  }

  function showUnavailable(notice: string) {
    // 未拿到可靠回执时只撤销候选，保留本地版本和缺失目录提示。
    if (state.value) state.value.preview = null
    current.value = ''
    return notice
  }

  function showReport(action: ResourceAction, result: ResourceCheck | null) {
    if (!result) return showUnavailable(t('resource.unconfirmed'))
    // 运行中移走资源也触发全局提醒，重复读取同一目录不会重复弹窗。
    observe(result)
    // 不完整的回执可能省略版本；旧版本仍可用于展示，但更新授权只认新回执。
    state.value = { ...result, local: result.local ?? state.value?.local }
    // 宿主未指定来源时保留仍有效的本地选择，来源移除后才改用列表首项。
    selected.value = result.selected ?? result.sources.find(item => item.id === selected.value)?.id ?? result.sources[0]?.id ?? ''
    const key = resourceErrorKey(result.errorCode)
    const notice = key ? t(key) : result.error ?? ''
    // 普通业务反馈没有诊断号，不应因展示这一消息而另记一次故障。
    const message = result.operationId ? handledFailure('resources_check', result, { notice, phase: action }) : notice
    // 仅在已有逐项进度时保留失败对比。未开始发布的过期预览必须随宿主回执撤下。
    if (!message || result.missing || (!finished.size && !current.value)) {
      comparison.value = null
      resetProgress()
    }
    return message
  }

  function sourceArgs(action: ResourceAction): [] | [string] {
    // 确认更新沿用主进程锁定的提交，只有检测和全量拉取能显式选择来源。
    if (!selected.value || !['check', 'restore'].includes(action)) return []
    return [selected.value]
  }

  function publishResult(action: ResourceAction, result: ResourceCheck | null, notice: string) {
    if (action === 'read') {
      readFailure.value = notice
      return
    }
    const title = t(actionTitle[action])
    // 没有回执时结果未确认；在本页与离页共用同一个操作结果。
    if (notice) return void showNotification(result ? 'error' : 'warning', title, notice)
    if (action === 'edit' || !result || result.missing) return
    const [type, key] = resourceOutcome(action, result)
    showNotification(type, title, t(key))
  }

  async function run(action: ResourceAction) {
    const desktop = window.ssmt4Desktop
    if (!desktop || active.value) return
    active.value = action
    resetProgress()
    // 部分失败后仍可展示该提交的对比，更新按钮只认主进程当前有效的候选。
    comparison.value = action === 'apply' ? state.value?.preview ?? null : null
    let unsubscribe: (() => void) | undefined
    let result: ResourceCheck | null = null
    let notice = ''
    try {
      // 订阅随操作结束，跳到其他设置页不会漏掉已完成项。
      if (action === 'apply') unsubscribe = desktop.onResourceProgress(progress)
      result = await desktop.resourceCheck(action, ...sourceArgs(action))
      notice = showReport(action, result)
      if (!notice) readFailure.value = ''
    } catch (cause) {
      // 更新请求可能已经开始，传输失败时不能把未确认的操作说成未执行。
      const fallback = t(transfersResources(action) ? 'resource.unconfirmed' : 'resource.connectionFailed')
      notice = showUnavailable(handledFailure('resources_check', cause, { notice: fallback, phase: action }))
    } finally {
      unsubscribe?.()
      active.value = undefined
    }
    // 缺失目录会挂载原生对话框，先让通知入口看到实际的顶层容器。
    await nextTick()
    publishResult(action, result, notice)
  }

  return { state, selected, active, readFailure, comparison, finished, total, current, run }
})
