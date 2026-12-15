import { handledFailure } from '@/diagnostics/operations'
import { useModPreferences } from '@/composables/mods/useModPreferences'
import { useRemoteMods } from '@/composables/mods/useRemoteMods'
import type { GameResource } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import { hasLoaderAssignment, profileDefaults, profileKey, profileSnapshot, readProfileSnapshot } from '@/features/games/profile'
import type { MigotoBridge, MigotoSnapshot } from '@/features/mods/migoto'
import type { LocalModEntry } from '@/features/mods/model'
import { resolveAssignment, useWorkspaceDerived, type WorkspaceProfile } from '@/features/mods/workspace'

// 编辑器的初始选项不能成为未保存游戏的分配。只有原始档案明确记录模式才使用补齐后的字段。
async function readGameProfileSafe(game: GameResource): Promise<{ id: string, record?: WorkspaceProfile, error?: string }> {
  const defaults = profileDefaults(game.id, game.name)
  try {
    const { expected, profile } = window.ssmt4Desktop
      ? await readProfileSnapshot(game.id, defaults)
      : profileSnapshot(JSON.parse(localStorage.getItem(profileKey(game.id)) ?? 'null'), defaults)
    const assigned = hasLoaderAssignment(expected)
    return { id: game.id, record: { profile, mode: assigned ? profile.launch.migotoMode : undefined } }
  } catch (cause) {
    // 单款游戏的档案损坏不影响其他游戏，也不能沿用该游戏上一次读取到的目录。
    const error = handledFailure('profile_read', cause, { notice: 'game.profile.readFailed', gameId: game.id })
    return { id: game.id, error }
  }
}

async function fetchMigotoSnapshot(bridge?: MigotoBridge) {
  // 浏览器预览缺少宿主时没有可管理的目录，不能假装存在本地部署。
  if (!bridge) return
  const reply = await bridge.read()
  if ('error' in reply) throw new Error(reply.error, { cause: reply })
  return reply
}

/** 设置是加载器分配的唯一入口。这里读取游戏档案和资源快照，只写 Mod 内容与页面偏好。 */
export function useModWorkspace(requestedGameId: () => string) {
  const bridge = import.meta.client ? window.ssmt4Desktop?.modManagement : undefined
  const t = useUiText()
  const { available, games, pinned, current, busy: gamesBusy, refresh: refreshGames } = useHomeGames()
  const saved = useSavedGameInfo(games)
  const migotoSnapshot = shallowRef<MigotoSnapshot>()
  const migotoLoading = ref(false)
  const refreshing = ref(false)
  const profiles = shallowRef<Record<string, WorkspaceProfile>>({})
  const localModsByTask = ref<Record<string, LocalModEntry[]>>({})
  const manualGameId = ref('')
  const busy = computed(() => refreshing.value || gamesBusy.value || migotoLoading.value)
  let loadRevision = 0

  const derived = useWorkspaceDerived({
    games, current, requestedGameId, manualGameId,
    migotoSnapshot, profiles, localModsByTask,
    resolveDisplayName: saved.name,
  })
  // 原生库有自己的存储协议，不允许读取同渲染版本的通用库或向它提交下载。
  const workspace = computed(() => busy.value || derived.native.value ? undefined : derived.assignment.value?.workspace)
  const local = useLocalMods(bridge, { selected: derived.selectedEntry, workspace, verifyTarget }, localModsByTask)
  const remote = useRemoteMods(derived.selectedEntry, workspace, verifyTarget)
  const preferences = useModPreferences()

  function readFailed(cause: unknown) {
    // 根目录状态不可读会影响全部游戏，任何旧任务都不能继续作为写入目标。
    migotoSnapshot.value = undefined
    profiles.value = {}
    showNotification('error', t('mods.title'), t(handledFailure('migoto_read', cause, 'migoto.readFailed')))
  }

  // 另一个窗口可能已经改派或重装。旧选择只能取消，绝不能向新目录重放原操作。
  async function verifyTarget() {
    // 提交前保存用户实际看到的目标。等待宿主期间也可能切换游戏或触发刷新。
    const entry = derived.selectedEntry.value
    const task = entry?.importer?.taskId
    const before = derived.assignment.value
    if (busy.value || !entry || !task || !before) return false
    const revision = loadRevision
    const current = () => !busy.value && revision === loadRevision && before === derived.assignment.value
    try {
      const [snapshot, row] = await Promise.all([fetchMigotoSnapshot(bridge), readGameProfileSafe(entry.game)])
      if (!current()) return false
      const importer = snapshot?.importers.find(item => item.gameId === entry.game.id)
      const next = resolveAssignment(row.record?.mode, importer)
      // 同一任务可能迁移数据根，原生映射也可能在更新游戏资源后指向另一套库。
      if (next?.mode === before.mode && next.nativeFolder === before.nativeFolder && importer?.taskId === task
        && importer.id === entry.importer?.id && snapshot?.dataDir === migotoSnapshot.value?.dataDir) return true
      if (row.error) {
        // 只撤回故障游戏的记录，其他游戏仍然可以正常浏览。
        const updated = { ...profiles.value }
        delete updated[row.id]
        profiles.value = updated
        showNotification('error', t('mods.title'), t(row.error))
      } else {
        showNotification('warning', t('mods.title'), t('mods.workspace.assignmentChanged'))
        await loadWorkspaceDetails()
      }
    } catch (cause) {
      if (current()) readFailed(cause)
    }
    return false
  }

  async function loadWorkspaceDetails() {
    const revision = ++loadRevision
    migotoLoading.value = true
    try {
      // 档案和能力列表组成同一批次，避免新档案短暂借用旧资源。
      const [snapshot, rows] = await Promise.all([
        fetchMigotoSnapshot(bridge),
        Promise.all(games.value.map(readGameProfileSafe)),
      ])
      if (revision !== loadRevision) return
      migotoSnapshot.value = snapshot
      profiles.value = Object.fromEntries(rows.flatMap(item => item.record ? [[item.id, item.record]] : []))
      // 一次刷新可能同时遇到多个损坏档案。每款游戏单独展示状态，通知只发一次。
      const error = rows.find(item => item.error)?.error
      if (error) showNotification('error', t('mods.title'), t(error))
    } catch (cause) {
      if (revision !== loadRevision) return
      readFailed(cause)
    } finally {
      if (revision === loadRevision) migotoLoading.value = false
    }
  }

  // 游戏列表与分配必须在一起刷新。中途不能让旧档案和新游戏目录触发一次额外扫描。
  async function refreshAll() {
    if (refreshing.value) return
    refreshing.value = true
    try {
      await refreshGames()
      await loadWorkspaceDetails()
    } catch (cause) {
      readFailed(cause)
    } finally {
      refreshing.value = false
    }
  }

  // 读取全部游戏供侧边栏统计。迟到的响应不得恢复已切换或已卸载任务的操作权限。
  watch(() => games.value.map(game => game.id).join('\0'), () => {
    if (!refreshing.value) void loadWorkspaceDetails()
  }, { immediate: true })
  onScopeDispose(() => { loadRevision++ })

  return {
    available,
    pinned,
    busy,
    migotoSnapshot,
    ...preferences,
    ...derived,
    ...local,
    ...remote,
    workspace,
    selectGame(gameId: string) { manualGameId.value = gameId },
    refreshAll,
    verifyTarget,
    loadWorkspaceDetails,
  }
}
