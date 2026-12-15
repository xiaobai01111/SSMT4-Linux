import { computed, onScopeDispose, ref, shallowRef } from 'vue'
import type { UiTranslator } from '@/composables/useUiText'
import { handledFailure } from '@/diagnostics/operations'
import { replyValue, type DownloadJob, type ProtonReply } from '@/desktop/bridge'
import { activeDownloadJob } from '@/features/downloads/jobs'
import { downloadFailureText } from '@/features/downloads/notices'

type Downloads = NonNullable<Window['ssmt4Desktop']>['downloads']
const failures = {
  read: { key: 'onboarding.runtime.taskReadFailed', action: 'downloads_list' },
  change: { key: 'download.failure.change', action: 'downloads_change' },
} as const
type TaskAction = keyof typeof failures

export function useRuntimeDownload(source: { bridge?: Downloads, component?: string }, rescan: () => Promise<void>, t: UiTranslator) {
  const { bridge, component } = source
  const task = shallowRef<DownloadJob>()
  const error = ref('')
  const pending = ref(false)
  let timer: number | undefined
  let closed = false
  // 暂停或读取失败仍占用当前跟踪位，不能把正在处理的任务当作已消失。
  const tracked = computed(() => !!task.value && activeDownloadJob(task.value))
  const running = computed(() => tracked.value && task.value?.phase !== 'paused' && !error.value)

  // 仅追踪本页显式提交的任务号；离开引导不会恢复业务轮询或取消宿主任务。
  onScopeDispose(() => { closed = true; clearTimeout(timer) })

  function recordFailure(action: TaskAction, cause: unknown, fallback: string) {
    const notice = downloadFailureText(cause, fallback, t)
    error.value = handledFailure(failures[action].action, cause, { notice, taskId: task.value?.jobId })
  }

  async function command(action: TaskAction, send: () => Promise<ProtonReply<DownloadJob>>) {
    if (pending.value) return
    pending.value = true
    // 安排下一轮前先完成当前读写；旧的定时查询不能覆盖用户的新操作。
    clearTimeout(timer)
    const fallback = t(failures[action].key)
    try {
      const result = await replyValue(send(), fallback)
      if (closed) return
      task.value = result
      error.value = ''
      // 直接重扫本机版本库，不走受 pending 限制的“重新检查本机”按钮。
      if (result.phase === 'complete') await rescan()
      if (running.value) timer = window.setTimeout(refresh, 1_000)
    } catch (cause) {
      if (!closed) recordFailure(action, cause, fallback)
    } finally {
      pending.value = false
    }
  }

  function refresh() {
    const id = task.value?.jobId
    // 重试查询保留原任务号；不会像重新入队一样触发新下载。
    if (bridge && id) return command('read', () => bridge.get(id))
  }

  function resume() {
    // 暂停不会自动恢复传输；只有用户明确选择继续才会走这个入口。
    const current = task.value
    if (bridge && current?.actions?.includes('resume')) return command('change', () => bridge.resume(current.jobId))
  }

  function enqueue(releaseId: string) {
    if (bridge && component && !tracked.value) return command('change', () => bridge.enqueue(component, releaseId))
  }

  return { task, error, pending, tracked, running, enqueue, refresh, resume }
}
