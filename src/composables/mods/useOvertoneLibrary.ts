import { handledFailure, pollRecovered } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import { gameErrorKey } from '@/features/games/error'
import type { MigotoMode } from '@/features/games/launch'
import type { OvertoneChange, OvertoneLibrary } from '@/features/mods/migoto'
import type { ComputedRef } from 'vue'

type Target = { gameId: string, taskId?: string, mode: MigotoMode }

// 列表和导入不要求旧版本，启停和方案变更必须绑定到渲染时的快照。
function operationFor(change: OvertoneChange | undefined, revision?: string) {
  if (!change) return { kind: 'list' as const }
  if (change.kind === 'import' || change.kind === 'import-archive') return change
  return { ...change, revision }
}

// 只持有当前任务的原生库快照，切换游戏后丢弃仍在读取的上一份回执。
export function useOvertoneLibrary(
  target: ComputedRef<Target | undefined>,
  options: { verifyTarget?: () => Promise<boolean>, refreshOnFocus?: boolean } = {},
) {
  const t = useUiText()
  const browser = globalThis.window
  const bridge = browser?.ssmt4Desktop?.modManagement
  const view = shallowRef<OvertoneLibrary>()
  const busy = ref(false)
  const error = ref('')
  // 列表、目录和单图读取都要求同一组任务身份。只按标识变化重读。
  const context = computed(() => {
    const entry = target.value
    if (!entry?.taskId || !bridge) return
    return { gameId: entry.gameId, taskId: entry.taskId, mode: entry.mode, bridge }
  })
  const key = computed(() => context.value ? `${context.value.gameId}:${context.value.taskId}:${context.value.mode}` : '')
  let generation = 0

  // 成功回执和错误提示都只归属于发起动作的那一次选择。
  function current(ticket: number) {
    return ticket === generation
  }

  // 原生库首次打开会创建目录，和导入、启停、搭配一样要核对分配。
  async function verified(ticket: number) {
    if (options.verifyTarget && !await options.verifyTarget()) return false
    return current(ticket)
  }

  function invalidate() {
    generation++
    busy.value = false
    view.value = undefined
    error.value = ''
  }

  function reportCurrent(ticket: number, cause: unknown, context: { gameId: string, taskId: string, polling: boolean }) {
    if (!current(ticket)) return
    const notice = gameErrorKey(cause) ?? (context.polling ? 'mods.overtone.readFailed' : 'mods.overtone.changeFailed')
    error.value = handledFailure('migoto_read', cause, { ...context, notice: t(notice) })
    // 操作失败后必须重读，不能继续对过期或部分更新的搭配执行下一步。
    view.value = undefined
  }

  async function run(change?: OvertoneChange) {
    if (!context.value || busy.value || (change && !view.value)) return false
    const { gameId, taskId, mode, bridge } = context.value
    const ticket = generation
    busy.value = true
    error.value = ''
    // 只有基于快照作出的选择才携带修订号。导入由主进程单独弹出选择器。
    const operation = operationFor(change, view.value?.revision)
    try {
      if (change && !await verified(ticket)) return false
      const result = await bridge.mods(gameId, taskId, operation, mode)
      if (!current(ticket) || !result) return false
      if (!('presets' in result)) throw result
      // 读取恢复后结束这一任务的轮询诊断，下次独立故障使用新的记录。
      pollRecovered('migoto_read', { gameId, taskId })
      view.value = result
      return true
    } catch (cause) {
      reportCurrent(ticket, cause, { gameId, taskId, polling: !change })
      return false
    } finally {
      if (current(ticket)) busy.value = false
    }
  }

  // 路径仅供展示。打开目录始终由宿主通过游戏和任务号重新定位。
  async function openFolder() {
    if (!context.value) return
    const { gameId, taskId, mode, bridge } = context.value
    try {
      if (!await verified(generation)) return
      const result = await bridge.openModAssets(gameId, taskId, mode)
      if ('error' in result) throw result
    } catch (cause) {
      const message = handledFailure('migoto_read', cause, { gameId, taskId, notice: t('migoto.assets.openFailed') })
      showNotification('error', t('migoto.overtone.library'), message)
    }
  }

  // 按可见条目的 ID 读取单张封面，列表回执不含图片，离屏条目无需调用宿主。
  async function cover(id: string) {
    if (!context.value) return
    const { gameId, taskId, mode, bridge } = context.value
    const reply = await bridge.mods(gameId, taskId, { kind: 'cover', id }, mode)
    if ('error' in reply) throw reply
    return reply.image
  }

  const refresh = () => run()
  // 即使切换后很快回到相同任务，之前的回执也不再有效。
  watch(key, () => {
    invalidate()
    if (key.value) void refresh()
  }, { immediate: true, flush: 'sync' })

  // 用户从游戏返回后重新读取 Home 保存的搭配，不在后台持续轮询。
  const focus = () => { void refresh() }
  if (options.refreshOnFocus !== false) onMounted(() => browser?.addEventListener('focus', focus))
  onScopeDispose(() => {
    generation++
    browser?.removeEventListener('focus', focus)
  })
  return { view, busy, error, refresh, open: openFolder, cover, change: run }
}
