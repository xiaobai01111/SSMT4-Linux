import { handledFailure } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import { gameErrorKey } from '@/features/games/error'
import type { MigotoBridge, ModOperation, ModWorkspace } from '@/features/mods/migoto'
import type { GameModSummary, LocalModEntry } from '@/features/mods/model'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'
import type { ComputedRef, Ref } from 'vue'

/**
 * 管理当前选中游戏在所选渲染模式目录中的本地 Mod 列表与启停动作。
 * 通过递增请求与读取修订号防止过期响应覆盖最新状态。
 */
export function useLocalMods(bridge: MigotoBridge | undefined, target: {
  selected: ComputedRef<GameModSummary | undefined>
  verifyTarget: () => Promise<boolean>
  workspace: ComputedRef<ModWorkspace | undefined>
}, entries: Ref<Record<string, LocalModEntry[]>>) {
  const { selected, workspace, verifyTarget } = target
  const t = useUiText()
  const jobs = useVersionJobsStore()
  const reading = ref(false)
  const changing = ref(false)
  const localModBusy = computed(() => reading.value || changing.value)
  // 将桥接器、任务、工作区固定到同一份快照，避免复核期间切换后拼接不同目标。
  const context = computed(() => {
    const importer = selected.value?.importer
    if (!bridge || !importer?.taskId || !workspace.value) return
    const { gameId, taskId } = importer
    return { bridge, gameId, taskId, api: workspace.value, key: `${gameId}:${taskId}:${workspace.value}` }
  })
  const targetKey = computed(() => context.value?.key ?? '')
  const blockedTarget = ref('')
  const localModBlocked = computed(() => !!targetKey.value && blockedTarget.value === targetKey.value)
  let revision = 0
  let readRevision = 0
  let refreshAfterChange = false

  // 两类操作共用故障翻译；只有列表轮询会合并重复的诊断。
  function reportFailure(cause: unknown, { gameId, taskId, key, polling, fallback }: {
    gameId: string, taskId: string, key: string, polling?: boolean, fallback: string
  }) {
    const issue = gameErrorKey(cause)
    const blocked = issue === 'migoto.workspace.bodyConflict'
    if (blocked && key === targetKey.value) blockedTarget.value = key
    const notice = issue ? t(issue) : cause instanceof Error && cause.cause ? cause.message : t(fallback)
    const message = handledFailure('migoto_read', cause, { gameId, taskId, polling, notice })
    showNotification('error', t('mods.local.title'), message)
    return blocked
  }

  // 档案复核可能触发游戏切换，交接前须再确认调用方捕获的目标仍有效。
  async function verifyCurrent(current: () => boolean) {
    return await verifyTarget() && current()
  }

  function rejectReply(reply: { error: string } | { revision: string }): never {
    // 保留宿主诊断号。收到其他工作区的快照时使用本地列表的错误提示。
    const message = 'error' in reply ? reply.error : t('mods.local.failed')
    throw new Error(message, { cause: reply })
  }

  /** 向宿主分派操作；仅在可能部分写入的失败后要求重新扫描。 */
  async function run(operation: ModOperation) {
    if (!context.value) return false
    const { bridge, gameId, taskId, key, api } = context.value
    const request = ++revision
    const current = () => request === revision && key === targetKey.value
    // 列表查询开启故障去重，启停或导入动作则始终即时记录诊断编号。
    const polling = operation.kind === 'list'
    try {
      if (!polling && !await verifyCurrent(current)) return false
      const reply = await bridge.mods(gameId, taskId, operation, api)
      if (!current() || reply === null) return false
      if (!Array.isArray(reply)) rejectReply(reply)
      entries.value[key] = reply
      blockedTarget.value = ''
    } catch (cause) {
      if (!current()) return false
      return !reportFailure(cause, { gameId, taskId, key, polling, fallback: 'mods.local.failed' })
    }
    return false
  }

  /** 重新扫描受管本地 Mod 目录，并保留最后一次并发读盘的忙碌状态。 */
  async function refreshLocalMods() {
    // 等本地写入回执后再读盘，避免读到一半完成的批量操作。
    if (changing.value) {
      refreshAfterChange = true
      return
    }
    const request = ++readRevision
    refreshAfterChange = false
    reading.value = true
    try {
      await run({ kind: 'list' })
    } finally {
      if (request === readRevision) reading.value = false
    }
  }

  /** 提交启用、禁用、卸载或导入动作；若失败则补读一次磁盘真实目录以消除半变更偏差。 */
  async function changeLocalMods(operation: Exclude<ModOperation, { kind: 'list' }>) {
    if (localModBusy.value) return
    changing.value = true
    try {
      // 批量操作失败也可能已经改变磁盘，补读一次真实目录。
      if (await run(operation)) refreshAfterChange = true
    } finally {
      changing.value = false
      if (refreshAfterChange) await refreshLocalMods()
    }
  }

  /** 让宿主解析并打开受管目录，不将展示的绝对路径回传。 */
  async function openModFolder(entry?: LocalModEntry): Promise<string> {
    if (!context.value) return ''
    const { bridge, gameId, taskId, key, api } = context.value
    try {
      // 首次打开可能创建目录，也必须复核当前分配。
      if (!await verifyCurrent(() => key === targetKey.value)) return ''
      const reply = await bridge.openModFolder(gameId, taskId, entry?.id, api)
      if ('error' in reply) rejectReply(reply)
      return reply.path
    } catch (cause) {
      reportFailure(cause, { gameId, taskId, key, fallback: 'mods.local.openFolderFailed' })
      return ''
    }
  }

  // 切换安装目标和匹配的后台任务完成都重新读盘，不从作业回执推断目录内容。
  watch([targetKey, () => jobs.completedRemoteMods[targetKey.value]], ([key]) => {
    if (key) void refreshLocalMods()
    else refreshAfterChange = false
  }, { immediate: true })
  onScopeDispose(() => {
    revision++
    refreshAfterChange = false
  })
  return { localModBusy, localModBlocked, refreshLocalMods, changeLocalMods, openModFolder }
}
