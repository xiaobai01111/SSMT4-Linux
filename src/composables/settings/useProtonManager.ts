import type { UiTranslator } from '@/composables/useUiText'
import { handledFailure } from '@/diagnostics/operations'
import type { IpcFailure, ProtonFamily, ProtonImport, ProtonLibrary, ProtonReply, VersionKind } from '@/desktop/bridge'
import { errorText, replyValue } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import { versionLibrary } from '@/features/runtime/versionLibraries'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

// Rust 返回声明中的显示名和稳定错误码，界面只负责选择提示。
export function runtimeFailureText(reason: unknown, fallback: string, t: UiTranslator) {
  const reply = (reason instanceof Error ? reason.cause : undefined) as IpcFailure | undefined
  if (reply?.errorCode === 'VERSION_LIBRARY_OPERATION_FAILED') return fallback
  const kind = reply?.errorParams?.kind
  if (reply?.errorCode === 'VERSION_LIBRARY_BUSY' && typeof kind === 'string') {
    return t('proton.manager.busy', { kind })
  }
  return errorText(reason, fallback)
}

// 每个列表拥有自己的请求序号。较慢的旧扫描不能覆盖刚安装或卸载后的结果。
export function useVersionList<T>(read: ((force?: boolean) => Promise<ProtonReply<T>>) | undefined, initial: T, unavailable: string | (() => string)) {
  const t = useUiText()
  const data = shallowRef<T>(initial)
  const error = ref('')
  const loading = ref(false)
  const scope = getCurrentScope()
  let revision = 0
  async function refresh(force = false) {
    // 用户可能在原生操作返回前离开页面；此时不再发新的目录或列表请求。
    if (!read || !scope?.active) return
    const current = ++revision
    loading.value = true
    const fallback = typeof unavailable === 'string' ? unavailable : unavailable()
    try {
      const result = await replyValue(read(force), fallback)
      // 目录扫描与刷新可能交错；只采信最后一次发起的列表请求。
      if (current === revision) { data.value = result; error.value = '' }
    } catch (cause) {
      if (current === revision) error.value = handledFailure('runtime_list', cause, runtimeFailureText(cause, fallback, t))
    } finally {
      if (current === revision) loading.value = false
    }
  }
  return { data, error, loading, refresh }
}

export function useProtonManager(kind: VersionKind) {
  const t = useUiText()
  const desktop = import.meta.client ? window.ssmt4Desktop : undefined
  const bridge = desktop?.versions
  const component = versionLibrary(kind)
  const label = component?.label ?? kind
  const can = (action: NonNullable<typeof component>['actions'][number]) => component?.actions.includes(action) === true
  const unavailable = () => t('proton.manager.operationFailed', { kind: label })
  // 桌面桥仅在 Electron 内存在。浏览器预览不会尝试读写本地目录。
  const remote = useVersionList<ProtonFamily[]>(bridge && can('remote') ? force => bridge.remote(kind, force) : undefined, [], unavailable)
  const local = useVersionList<ProtonLibrary | null>(bridge && can('local') ? () => bridge.local(kind) : undefined, null, unavailable)
  const tracker = useVersionJobsStore()
  const jobs = computed(() => tracker.active.filter(job => job.kind === component?.storage))
  const isSubmitted = (releaseId: string) => Boolean(component && tracker.isSubmitted(component.storage, releaseId))
  const errors = computed(() => ({ remote: remote.error.value, local: local.error.value }))
  const loading = computed(() => ({ remote: remote.loading.value, local: local.loading.value }))
  const changing = ref(false)
  // 只有实际占槽的任务可能持有库锁；纯排队或稳定暂停不妨碍本地修改。
  const working = computed(() => jobs.value.some(job => job.phase !== 'queued' && job.phase !== 'paused'))

  function refresh(force = false) {
    // 两列同时刷新；本地扫描先返回时即可查看和卸载，独立于远程来源的响应。
    return Promise.all([local.refresh(), remote.refresh(force)])
  }

  // 原生选择器也占用操作状态，用户双击不会打开两个对话框。
  async function mutate<T>(operation: () => Promise<T>) {
    if (changing.value || working.value) return
    changing.value = true
    try { return await operation() }
    catch (error) {
      const notice = handledFailure('runtime_change', error, { notice: runtimeFailureText(error, unavailable(), t), phase: kind })
      showNotification('error', t('proton.manager.title', { kind: label }), notice)
    }
    finally { changing.value = false }
  }

  async function change(action: 'install' | 'remove' | 'forget', target: string) {
    if (!bridge || !can(action)) return
    // 入队不占用本地操作锁；由共享队列按发行版排除正在提交和未结束的任务。
    if (action === 'install') {
      if (changing.value || isSubmitted(target)) return
      // 提交失败由共享队列通知；已受理任务的回执可跨页面查看。
      await tracker.enqueue(kind, target)
      return
    }
    // 卸载只改变本地目录，不能删除曾经完成的历史回执。
    return mutate(async () => {
      const operation = action === 'forget' ? bridge.forget : bridge.remove
      await replyValue(operation(kind, target), unavailable())
      await local.refresh()
    })
  }

  function importInstalled() {
    if (!bridge || !can('import')) return
    return mutate<ProtonImport | null>(async () => {
      const result = await replyValue(bridge.importInstalled(kind), unavailable())
      if (result) await local.refresh()
      return result
    })
  }

  onMounted(() => refresh())
  // 页面在场时才重扫安装目录；离开后由下次挂载读取最终列表。
  watch(() => component && tracker.completed[component.storage], () => void local.refresh())
  return {
    available: Boolean(bridge && component), label, can, families: remote.data, library: local.data, jobs,
    errors, loading, changing, working, refresh, change, importInstalled, isSubmitted,
  }
}
