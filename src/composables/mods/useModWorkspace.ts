import { BrowserSaveUnprotected, writeDraftStorage } from '@/features/storage/browser'
import { configPublicationNotice, configReadOnlyNotice, handledFailure } from '@/diagnostics/operations'
import { useModPreferences } from '@/composables/mods/useModPreferences'
import { useRemoteMods } from '@/composables/mods/useRemoteMods'
import type { GameResource } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import { gameErrorKey } from '@/features/games/error'
import type { MigotoMode } from '@/features/games/launch'
import { patchMigotoLaunch, sameMigotoInputs } from '@/features/games/migoto'
import { parseProfile, profileDefaults, profileKey, readDesktopProfile, readDesktopProfileRecord, readProfile, type GameProfile } from '@/features/games/profile'
import type { MigotoBridge, MigotoSnapshot } from '@/features/mods/migoto'
import type { LocalModEntry } from '@/features/mods/model'
import { useWorkspaceDerived } from '@/features/mods/workspace'

/**
 * 单款游戏配置读取结果：保留可选配置与诊断消息，
 * 避免批量读取多款游戏配置时静默丢弃单个故障。
 */
interface ProfileReadResult {
  id: string
  profile: GameProfile | null
  error: string
}

/**
 * 校验并解包 3DMigoto 桥接回执。
 * 宿主返回结构化错误时统一转换为 Error 交给调用方生成诊断号。
 */
function unwrapMigotoReply(reply: MigotoSnapshot | { error: string } | undefined): MigotoSnapshot | undefined {
  if (!reply) return undefined
  if ('error' in reply) throw new Error(reply.error, { cause: reply })
  return reply
}

/**
 * 读取单款游戏的已保存配置。
 * 没有桌面桥或尚未保存配置时回退到浏览器本地配置，避免预览模式空白。
 */
async function readGameProfileSafe(game: GameResource): Promise<ProfileReadResult> {
  const defaults = profileDefaults(game.id, game.name)
  try {
    const desktop = await readDesktopProfile(game.id, defaults)
    const profile = desktop ?? readProfile(profileKey(game.id), defaults)
    return { id: game.id, profile, error: '' }
  } catch (cause) {
    // 单游戏读取失败不阻断其余游戏统计，仍保留诊断编号供页面提示。
    const error = handledFailure('profile_read', cause, { notice: 'game.profile.readFailed', gameId: game.id })
    return { id: game.id, profile: null, error }
  }
}

/**
 * 从桌面桥或浏览器存储写入单款游戏配置。
 * 序列化、配额超限或宿主校验失败均上抛统一 Error。
 */
async function writeGameProfile(gameId: string, profile: Record<string, unknown>) {
  const bridge = import.meta.client ? window.ssmt4Desktop?.gameProfiles : undefined
  try {
    const payload = JSON.stringify(profile)
    if (!bridge) {
      await writeDraftStorage(profileKey(gameId), payload)
      return
    }
    const reply = await bridge.save(gameId, payload)
    if ('error' in reply) {
      const published = configPublicationNotice(reply)
      if (published) return handledFailure('profile_save', reply, { notice: published, gameId })
      throw new Error(reply.error, { cause: reply })
    }
  } catch (cause) {
    throw cause instanceof Error ? cause : new Error(String(cause), { cause })
  }
}

/**
 * 把数组形式的个人配置读取结果归并成按游戏 ID 索引的对象与首条诊断错误。
 */
function collectProfileResults(results: readonly ProfileReadResult[]) {
  const record: Record<string, GameProfile> = {}
  let firstError = ''
  for (const item of results) {
    if (item.profile) record[item.id] = item.profile
    if (!firstError && item.error) firstError = item.error
  }
  return { record, firstError }
}

/** 拉取桌面端最新的 3DMigoto 快照，非桌面环境下直接返回空值。 */
async function fetchMigotoSnapshot(bridge: MigotoBridge | undefined): Promise<MigotoSnapshot | undefined> {
  if (!bridge) return undefined
  return unwrapMigotoReply(await bridge.read())
}

/** 集中维护 Mod 管理页所需的游戏列表、3DMigoto 状态、页面偏好与本地 Mod 统计。 */
export function useModWorkspace(requestedGameId: () => string) {
  const bridge = import.meta.client ? window.ssmt4Desktop?.migoto : undefined
  const t = useUiText()
  const { available, loaded, games, pinned, current, busy: gamesBusy, refresh: refreshGames } = useHomeGames()
  const saved = useSavedGameInfo(games)

  const migotoSnapshot = shallowRef<MigotoSnapshot>()
  const migotoLoading = ref(false)
  const profiles = ref<Record<string, GameProfile>>({})
  const localModsByTask = ref<Record<string, LocalModEntry[]>>({})
  const manualGameId = ref('')
  const togglingGameMigoto = ref(false)
  const cleanupWarning = shallowRef<{ text: string, partial: boolean }>()
  const cleanupReadFailed = ref(false)
  useFeedbackNotice(() => {
    const issue = cleanupWarning.value
    if (!issue) return
    const stale = cleanupReadFailed.value
    return {
      type: 'warning', title: t('mods.settings.title'), persistent: true,
      text: stale ? `${t(issue.text)} ${t('migoto.cleanup.statusUnavailable')}` : t(issue.text),
      action: stale ? {
        label: t('migoto.cleanup.refresh'), run: loadWorkspaceDetails, disabled: () => migotoLoading.value,
      } : undefined,
    }
  })

  // 递增修订号防止慢响应覆盖用户后续切换或手动刷新得到的最新快照。
  let loadRevision = 0

  const derived = useWorkspaceDerived({
    games,
    current,
    requestedGameId,
    manualGameId,
    migotoSnapshot,
    profiles,
    localModsByTask,
    resolveDisplayName: saved.name,
  })
  const local = useLocalMods(bridge, derived.selectedEntry, localModsByTask)
  const remote = useRemoteMods(derived.selectedEntry)
  const preferences = useModPreferences()

  // 安装状态只跟踪当前选中游戏，用于判断设置面板中单游戏开关的可用前置条件。
  const { status: installStatus, reading: installReading, refresh: refreshInstallStatus } = useGameInstallStatus(
    () => derived.selectedGameId.value || undefined,
  )
  const busy = computed(() => gamesBusy.value || migotoLoading.value || togglingGameMigoto.value)

  function markCleanupRead(cleanup: typeof cleanupWarning.value, failed: boolean) {
    if (cleanup && cleanup === cleanupWarning.value) cleanupReadFailed.value = failed
  }

  function applyProfileResults(results: readonly ProfileReadResult[], cleanup: typeof cleanupWarning.value) {
    const { record, firstError } = collectProfileResults(results)
    // 读失败时保留上次已确认的开关，不把未能确认当成已经关闭。
    markCleanupRead(cleanup, !!firstError)
    profiles.value = cleanup && firstError ? { ...profiles.value, ...record } : record
    if (firstError) showNotification('error', t('mods.title'), t(firstError))
  }

  function reportWorkspaceReadFailure(cause: unknown) {
    showNotification('error', t('mods.title'), t(handledFailure('migoto_read', cause, 'migoto.readFailed')))
  }

  /** 重新拉取 3DMigoto 状态与全部已登记游戏的启动配置。 */
  async function loadWorkspaceDetails() {
    const revision = ++loadRevision
    const cleanup = cleanupWarning.value?.partial ? cleanupWarning.value : undefined
    migotoLoading.value = true
    try {
      const [snapshot, loadedProfiles] = await Promise.all([
        fetchMigotoSnapshot(bridge),
        Promise.all(games.value.map(readGameProfileSafe)),
      ])
      if (revision !== loadRevision) return
      migotoSnapshot.value = snapshot
      applyProfileResults(loadedProfiles, cleanup)
    } catch (cause) {
      // 慢响应的失败不能覆盖较新的工作区刷新。
      if (revision !== loadRevision) return
      markCleanupRead(cleanup, true)
      reportWorkspaceReadFailure(cause)
    } finally {
      if (revision === loadRevision) migotoLoading.value = false
    }
  }

  /** 刷新游戏列表、3DMigoto 快照与当前游戏安装状态。 */
  async function refreshAll() {
    try {
      await refreshGames()
      await Promise.all([loadWorkspaceDetails(), refreshInstallStatus()])
      await local.refreshLocalMods()
    } catch (cause) {
      reportWorkspaceReadFailure(cause)
    }
  }

  /** 切换顶部卡片与各子面板关注的目标游戏。 */
  function selectGame(gameId: string) {
    manualGameId.value = gameId
  }

  // 部分清理才需要补读实际部署；未开始清理时保留先前状态。
  function reportToggleFailure(cause: unknown, gameId: string) {
    const key = gameErrorKey(cause)
    if (key === 'migoto.cleanup.kept' || key === 'migoto.cleanup.partial') {
      const partial = key === 'migoto.cleanup.partial'
      cleanupWarning.value = { text: handledFailure('profile_save', cause, { notice: key, gameId }), partial }
      return partial
    }
    const message = handledFailure('profile_save', cause, { notice: configReadOnlyNotice(cause) ?? 'game.profile.desktopSaveFailed', gameId })
    showNotification('error', t('mods.settings.title'), t(message))
    return false
  }

  function publishProfile(gameId: string, profile: GameProfile, warning?: string) {
    profiles.value = { ...profiles.value, [gameId]: profile }
    if (warning) showNotification('warning', t('mods.settings.title'), t(warning))
  }

  function reconcileToggleProfile(gameId: string, record: Record<string, unknown> | null, context: {
    base: GameProfile, defaults: GameProfile, pending: GameProfile,
    patch: { migotoEnabled: boolean, migotoMode?: MigotoMode },
  }) {
    const { base, defaults, pending, patch } = context
    if (!record) return pending
    const latest = parseProfile(JSON.stringify(record), defaults)
    if (!patch.migotoEnabled || sameMigotoInputs(base, latest))
      return { ...latest, launch: { ...latest.launch, ...patch } }
    publishProfile(gameId, latest, 'migoto.check.profileChanged')
  }

  /** 切换当前选中游戏的 3DMigoto 启动开关并同步刷新部署状态。 */
  async function toggleSelectedGameMigoto(enabled: boolean, mode?: MigotoMode): Promise<boolean> {
    const entry = derived.selectedEntry.value
    const base = derived.selectedProfile.value
    if (!entry || !base || togglingGameMigoto.value) return false
    const gameId = entry.game.id
    const defaults = profileDefaults(gameId, entry.game.name)
    const patch = mode ? { migotoEnabled: enabled, migotoMode: mode } : { migotoEnabled: enabled }
    let updated: GameProfile = { ...base, launch: { ...base.launch, ...patch } }
    togglingGameMigoto.value = true
    cleanupWarning.value = undefined
    cleanupReadFailed.value = false
    try {
      // 保存前读取最新原始档案，避免快捷操作覆盖其他字段或使用过期的检测结果。
      const record = await readDesktopProfileRecord(gameId)
      const latest = reconcileToggleProfile(gameId, record, { base, defaults, pending: updated, patch })
      if (!latest) return false
      updated = latest
      const warning = await writeGameProfile(gameId, patchMigotoLaunch(record ?? base, patch))
      publishProfile(gameId, updated, warning)
      // 禁用单游戏开关会触发后端清理部署目录，需要同步刷新快照。
      const refreshed = await fetchMigotoSnapshot(bridge)
      migotoSnapshot.value = refreshed ?? migotoSnapshot.value
      return true
    } catch (cause) {
      if (cause instanceof BrowserSaveUnprotected) {
        publishProfile(gameId, updated, 'dataRecovery.browserSaveUnprotected')
        return true
      }
      if (reportToggleFailure(cause, gameId)) await loadWorkspaceDetails()
      return false
    } finally {
      togglingGameMigoto.value = false
    }
  }

  // 游戏清单变化后自动重读对应的导入器和个人配置，保证统计数字与下拉选项同步。
  watch(() => games.value.map(game => game.id).join('\0'), () => {
    void loadWorkspaceDetails()
  }, { immediate: true })

  return {
    available,
    loaded,
    games,
    pinned,
    busy,
    migotoSnapshot,
    migotoLoading,
    installStatus,
    installReading,
    ...preferences,
    togglingGameMigoto,
    ...derived,
    ...local,
    ...remote,
    selectGame,
    refreshAll,
    toggleSelectedGameMigoto,
  }
}
