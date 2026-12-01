import { handledFailure } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import type { MigotoBridge, ModOperation } from '@/features/mods/migoto'
import type { GameModSummary, LocalModEntry } from '@/features/mods/model'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'
import type { ComputedRef, Ref } from 'vue'

/**
 * 管理当前选中游戏在受管目录（`Mod` 与 `.Mod`）中的本地 Mod 列表与启停动作。
 * 通过递增请求与读取修订号防止过期响应覆盖最新状态。
 */
export function useLocalMods(bridge: MigotoBridge | undefined, selected: ComputedRef<GameModSummary | undefined>,
  entries: Ref<Record<string, LocalModEntry[]>>) {
  const t = useUiText()
  const jobs = useVersionJobsStore()
  const reading = ref(false)
  const changing = ref(false)
  const localModBusy = computed(() => reading.value || changing.value)
  const targetKey = computed(() => {
    const target = selected.value?.importer
    return target?.taskId ? `${target.gameId}:${target.taskId}` : ''
  })
  let revision = 0
  let readRevision = 0
  let refreshAfterChange = false

  /** 向宿主分派单次本地 Mod 操作，并验证响应回来时目标任务未切换。 */
  async function run(operation: ModOperation) {
    const target = selected.value?.importer
    const task = target?.taskId
    if (!bridge || !target || !task) return true
    const { gameId } = target
    const request = ++revision
    const key = targetKey.value
    const current = () => request === revision && key === targetKey.value
    // 列表查询开启故障去重，启停或导入动作则始终即时记录诊断编号。
    const polling = operation.kind === 'list'
    try {
      const reply = await bridge.mods(gameId, task, operation)
      if (!current() || reply === null) return true
      if (!Array.isArray(reply)) throw new Error(reply.error, { cause: reply })
      entries.value[task] = reply
    } catch (cause) {
      if (!current()) return true
      const message = handledFailure('migoto_read', cause, {
        gameId, taskId: task, polling,
        notice: cause instanceof Error && cause.cause ? cause.message : t('mods.local.failed'),
      })
      showNotification('error', t('mods.local.title'), message)
      return false
    }
    return true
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
      if (!await run(operation)) refreshAfterChange = true
    } finally {
      changing.value = false
      if (refreshAfterChange) await refreshLocalMods()
    }
  }

  /** 让宿主解析并打开受管目录，不将展示的绝对路径回传。 */
  async function openModFolder(entry?: LocalModEntry): Promise<string> {
    const target = selected.value?.importer
    const task = target?.taskId
    if (!bridge || !target || !task) return ''
    try {
      const reply = await bridge.openModFolder(target.gameId, task, entry?.id)
      if ('error' in reply) throw new Error(reply.error, { cause: reply })
      return reply.path
    } catch (cause) {
      const message = handledFailure('migoto_read', cause, {
        gameId: target.gameId, taskId: task,
        notice: cause instanceof Error && cause.cause ? cause.message : t('mods.local.openFolderFailed'),
      })
      showNotification('error', t('mods.local.title'), message)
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
  return { localModBusy, refreshLocalMods, changeLocalMods, openModFolder }
}
