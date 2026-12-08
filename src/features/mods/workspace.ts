import { computed, type ComputedRef, type Ref } from 'vue'
import type { GameResource } from '@/desktop/bridge'
import type { GameProfile } from '@/features/games/profile'
import type { MigotoSnapshot } from './migoto'
import { formatGameDataSubdir, isGameMigotoEnabled, type GameModSummary, type LocalModEntry } from './model'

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

/** 所有卡片、目录和操作目标都从同一个选中游戏派生。 */
export function useWorkspaceDerived(context: {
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
