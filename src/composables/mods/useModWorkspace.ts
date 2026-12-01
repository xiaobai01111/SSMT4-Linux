import { BrowserSaveUnprotected, writeDraftStorage } from '@/features/storage/browser'
import { handledFailure } from '@/diagnostics/operations'
import { useModPreferences } from '@/composables/mods/useModPreferences'
import { useRemoteMods } from '@/composables/mods/useRemoteMods'
import type { GameResource } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import { profileDefaults, profileKey, readDesktopProfile, readProfile, type GameProfile } from '@/features/games/profile'
import type { MigotoBridge, MigotoSnapshot } from '@/features/mods/migoto'
import {
  formatGameDataSubdir,
  isGameMigotoEnabled,
  type GameModSummary,
  type LocalModEntry,
} from '@/features/mods/model'
import type { ComputedRef, Ref } from 'vue'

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
async function writeGameProfile(gameId: string, profile: GameProfile): Promise<void> {
  const bridge = import.meta.client ? window.ssmt4Desktop?.gameProfiles : undefined
  try {
    const payload = JSON.stringify(profile)
    if (!bridge) {
      await writeDraftStorage(profileKey(gameId), payload)
      return
    }
    const reply = await bridge.save(gameId, payload)
    if ('error' in reply) throw new Error(reply.error, { cause: reply })
  } catch (cause) {
    throw cause instanceof Error ? cause : new Error(String(cause), { cause })
  }
}

/**
 * 决定工作区默认选中的游戏。
 * 优先沿用首页当前工作区，其次选择首个已登记 3DMigoto 导入器的游戏。
 */
function pickDefaultGameId(
  games: readonly GameResource[],
  pinnedCurrentId: string | undefined,
  importerGameIds: ReadonlySet<string>,
): string {
  if (pinnedCurrentId && games.some(game => game.id === pinnedCurrentId)) return pinnedCurrentId
  const supported = games.find(game => importerGameIds.has(game.id))
  return supported?.id ?? games[0]?.id ?? ''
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

/**
 * 构建单款游戏在 Mod 工作区中的展示与启用状态摘要。
 * 非 Proton 运行模式视为未启用 3DMigoto 加载。
 */
function buildGameSummary(
  game: GameResource,
  context: {
    displayName: string
    importer?: MigotoSnapshot['importers'][number]
    profile?: GameProfile
  },
): GameModSummary {
  const { displayName, importer, profile } = context
  const runtimeMode = profile?.runtime.mode === 'native' ? 'native' : 'proton'
  return {
    game,
    displayName,
    importer,
    migotoEnabled: isGameMigotoEnabled(profile),
    runtimeMode,
    profileLoaded: profile !== undefined,
  }
}

/** 拉取桌面端最新的 3DMigoto 快照，非桌面环境下直接返回空值。 */
async function fetchMigotoSnapshot(bridge: MigotoBridge | undefined): Promise<MigotoSnapshot | undefined> {
  if (!bridge) return undefined
  return unwrapMigotoReply(await bridge.read())
}

/** 从当前游戏和 3DMigoto 快照推导工作区统计指标与受管目录路径。 */
function computeWorkspaceStats(context: {
  games: readonly GameResource[]
  gameEntries: readonly GameModSummary[]
  migotoSnapshot: MigotoSnapshot | undefined
  selectedEntry: GameModSummary | undefined
  localMods: readonly LocalModEntry[]
}) {
  const { games, gameEntries, migotoSnapshot, selectedEntry, localMods } = context
  const dataDir = migotoSnapshot?.dataDir ?? ''
  const taskId = selectedEntry?.importer?.taskId
  return {
    totalGamesCount: games.length,
    migotoEnabledGamesCount: gameEntries.filter(entry => entry.migotoEnabled).length,
    supportedImportersCount: migotoSnapshot?.importers.length ?? 0,
    loadedModsCount: localMods.filter(entry => entry.enabled).length,
    disabledModsCount: localMods.filter(entry => !entry.enabled).length,
    disabledModsDirectory: formatGameDataSubdir(dataDir, taskId, '.Mod'),
    modsDirectory: formatGameDataSubdir(dataDir, taskId, 'Mod'),
    shaderFixesDirectory: formatGameDataSubdir(dataDir, taskId, 'ShaderFixes'),
  }
}

/** 集中派生当前选中游戏、统计卡片计数及受管目录路径，缩短主组合式函数长度。 */
function useWorkspaceDerived(context: {
  games: Ref<GameResource[]>
  current: ComputedRef<GameResource | undefined>
  requestedGameId: () => string
  manualGameId: Ref<string>
  migotoSnapshot: Ref<MigotoSnapshot | undefined>
  profiles: Ref<Record<string, GameProfile>>
  localModsByTask: Ref<Record<string, LocalModEntry[]>>
  resolveDisplayName: (game: GameResource) => string
}) {
  const { games, current, requestedGameId, manualGameId, migotoSnapshot, profiles, localModsByTask, resolveDisplayName } = context
  // 选定游戏顺序：URL 显式指定 > 页面下拉手动选择 > 首页工作区或首个支持导入器的游戏。
  const selectedGameId = computed(() => {
    const requested = requestedGameId()
    if (requested && games.value.some(game => game.id === requested)) return requested
    if (manualGameId.value && games.value.some(game => game.id === manualGameId.value)) return manualGameId.value
    const importerGames = new Set(migotoSnapshot.value?.importers.map(entry => entry.gameId) ?? [])
    return pickDefaultGameId(games.value, current.value?.id, importerGames)
  })
  const importerByGame = computed<Record<string, MigotoSnapshot['importers'][number]>>(() =>
    Object.fromEntries((migotoSnapshot.value?.importers ?? []).map(entry => [entry.gameId, entry])),
  )
  const gameEntries = computed<GameModSummary[]>(() => games.value.map(game =>
    buildGameSummary(game, {
      displayName: resolveDisplayName(game),
      importer: importerByGame.value[game.id],
      profile: profiles.value[game.id],
    }),
  ))
  const selectedEntry = computed(() => gameEntries.value.find(entry => entry.game.id === selectedGameId.value))
  const selectedProfile = computed(() => profiles.value[selectedGameId.value])
  const selectedImporter = computed(() => selectedEntry.value?.importer)
  // 任务号唯一对应一次安装，重装后不能用上一次扫描的条目发起卸载。
  const currentLocalMods = computed(() => localModsByTask.value[selectedImporter.value?.taskId ?? ''] ?? [])
  const stats = computed(() => computeWorkspaceStats({
    games: games.value,
    gameEntries: gameEntries.value,
    migotoSnapshot: migotoSnapshot.value,
    selectedEntry: selectedEntry.value,
    localMods: currentLocalMods.value,
  }))
  return {
    selectedGameId,
    gameEntries,
    selectedEntry,
    selectedProfile,
    selectedImporter,
    currentLocalMods,
    totalGamesCount: computed(() => stats.value.totalGamesCount),
    migotoEnabledGamesCount: computed(() => stats.value.migotoEnabledGamesCount),
    supportedImportersCount: computed(() => stats.value.supportedImportersCount),
    loadedModsCount: computed(() => stats.value.loadedModsCount),
    disabledModsCount: computed(() => stats.value.disabledModsCount),
    modsDirectory: computed(() => stats.value.modsDirectory),
    disabledModsDirectory: computed(() => stats.value.disabledModsDirectory),
    shaderFixesDirectory: computed(() => stats.value.shaderFixesDirectory),
  }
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

  /** 重新拉取 3DMigoto 状态与全部已登记游戏的启动配置。 */
  async function loadWorkspaceDetails() {
    const revision = ++loadRevision
    migotoLoading.value = true
    try {
      const [snapshot, loadedProfiles] = await Promise.all([
        fetchMigotoSnapshot(bridge),
        Promise.all(games.value.map(readGameProfileSafe)),
      ])
      if (revision !== loadRevision) return
      migotoSnapshot.value = snapshot
      const collected = collectProfileResults(loadedProfiles)
      profiles.value = collected.record
      if (collected.firstError) showNotification('error', t('mods.title'), t(collected.firstError))
    } catch (cause) {
      // 慢响应的失败不能覆盖较新的工作区刷新。
      if (revision === loadRevision) {
        showNotification('error', t('mods.title'), t(handledFailure('migoto_read', cause, 'migoto.readFailed')))
      }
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
      showNotification('error', t('mods.title'), t(handledFailure('migoto_read', cause, 'migoto.readFailed')))
    }
  }

  /** 切换顶部卡片与各子面板关注的目标游戏。 */
  function selectGame(gameId: string) {
    manualGameId.value = gameId
  }

  /** 切换当前选中游戏的 3DMigoto 启动开关并同步刷新部署状态。 */
  async function toggleSelectedGameMigoto(enabled: boolean): Promise<boolean> {
    const entry = derived.selectedEntry.value
    if (!entry || togglingGameMigoto.value) return false
    // 固定提交的游戏和草稿，等待写盘时切换选中项不能改变本笔保存结果。
    const base = derived.selectedProfile.value ?? profileDefaults(entry.game.id, entry.game.name)
    const updated: GameProfile = { ...base, launch: { ...base.launch, migotoEnabled: enabled } }
    togglingGameMigoto.value = true
    try {
      await writeGameProfile(entry.game.id, updated)
      profiles.value = { ...profiles.value, [entry.game.id]: updated }
      // 禁用单游戏开关会触发后端清理部署目录，需要同步刷新快照。
      const refreshed = await fetchMigotoSnapshot(bridge)
      if (refreshed) migotoSnapshot.value = refreshed
      return true
    } catch (cause) {
      if (cause instanceof BrowserSaveUnprotected) {
        profiles.value = { ...profiles.value, [entry.game.id]: updated }
        showNotification('warning', t('mods.settings.title'), t('dataRecovery.browserSaveUnprotected'))
        return true
      }
      const message = handledFailure('profile_save', cause, { notice: 'game.profile.desktopSaveFailed', gameId: entry.game.id })
      showNotification('error', t('mods.settings.title'), t(message))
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
