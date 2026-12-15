import { computed, type ComputedRef, type Ref } from 'vue'
import type { GameResource } from '@/desktop/bridge'
import type { GameProfile } from '@/features/games/profile'
import { loaderFor, type MigotoMode } from '../games/launch'
import { migotoCapability } from '../games/migoto'
import { nativeLibraryFolder } from './libraryModes'
import type { MigotoSnapshot, ModWorkspace } from './migoto'
import { formatGameDataSubdir, isGameMigotoEnabled, workspaceLayouts as layouts, type GameModSummary, type LocalModEntry } from './model'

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
  return {
    game,
    displayName,
    importer,
    migotoEnabled: isGameMigotoEnabled(profile),
  }
}

/** 从当前游戏和 3DMigoto 快照推导工作区统计指标与受管目录路径。 */
function computeWorkspaceStats(context: {
  games: readonly GameResource[]
  gameEntries: readonly GameModSummary[]
  migotoSnapshot: MigotoSnapshot | undefined
  selectedEntry: GameModSummary | undefined
  workspace?: ModWorkspace
  localMods: readonly LocalModEntry[]
}) {
  const { games, gameEntries, migotoSnapshot, selectedEntry, localMods } = context
  const paths = context.workspace && layouts[context.workspace]
  const dataDir = migotoSnapshot?.dataDir ?? ''
  const taskId = selectedEntry?.importer?.taskId
  return {
    totalGamesCount: games.length,
    migotoEnabledGamesCount: gameEntries.filter(entry => entry.migotoEnabled).length,
    supportedImportersCount: migotoSnapshot?.importers.length ?? 0,
    loadedModsCount: localMods.filter(entry => entry.enabled).length,
    disabledModsCount: localMods.filter(entry => !entry.enabled).length,
    disabledModsDirectory: paths ? formatGameDataSubdir(dataDir, taskId, paths.disabled) : '',
    modsDirectory: paths ? formatGameDataSubdir(dataDir, taskId, paths.mods) : '',
    shaderFixesDirectory: paths ? formatGameDataSubdir(dataDir, taskId, paths.shaders) : '',
  }
}

export type WorkspaceProfile = { profile: GameProfile, mode?: MigotoMode }

// 首次加载与写入前的复核共用相同的分配和元数据要求。
export function resolveAssignment(mode?: MigotoMode, importer?: MigotoSnapshot['importers'][number]) {
  if (!mode || !importer) return
  const ability = migotoCapability(mode, importer)
  const loader = loaderFor(mode)
  if (!ability || ability.workspace !== loader.workspace) return
  if (loader.library === 'common') return { ...ability, nativeFolder: '' }
  // 原生库元数据缺失时，保留不可用状态，不能降级为同渲染版本的普通包。
  const nativeFolder = nativeLibraryFolder(mode, importer)
  if (nativeFolder) return { ...ability, nativeFolder }
}

/** 所有卡片、目录和操作目标都从同一个选中游戏派生。 */
export function useWorkspaceDerived(context: {
  games: Ref<GameResource[]>
  current: ComputedRef<GameResource | undefined>
  requestedGameId: () => string
  manualGameId: Ref<string>
  migotoSnapshot: Ref<MigotoSnapshot | undefined>
  profiles: Ref<Record<string, WorkspaceProfile>>
  localModsByTask: Ref<Record<string, LocalModEntry[]>>
  resolveDisplayName: (game: GameResource) => string
}) {
  const { games, current, requestedGameId, manualGameId, migotoSnapshot, profiles, localModsByTask, resolveDisplayName } = context
  // 选定游戏顺序：URL 显式指定 > 侧栏手动选择 > 首页工作区或首个支持导入器的游戏。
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
      profile: profiles.value[game.id]?.profile,
    }),
  ))
  const selectedEntry = computed(() => gameEntries.value.find(entry => entry.game.id === selectedGameId.value))
  const selectedProfile = computed(() => profiles.value[selectedGameId.value])
  const selectedImporter = computed(() => selectedEntry.value?.importer)
  // 只接受该游戏当前声明的能力，不能借用历史目录、同版本的其他加载器或元数据。
  const assignment = computed(() => resolveAssignment(selectedProfile.value?.mode, selectedImporter.value))
  const assignmentIssue = computed(() => {
    if (!selectedEntry.value || assignment.value) return
    if (!migotoSnapshot.value) return 'migoto.readFailed'
    if (!selectedProfile.value) return 'game.profile.readFailed'
    if (selectedProfile.value.mode) return 'mods.workspace.unavailable'
    return selectedImporter.value ? 'mods.workspace.unassigned' : 'mods.sidebar.noImporter'
  })
  const native = computed(() => Boolean(assignment.value?.nativeFolder))
  const workspace = computed(() => native.value ? undefined : assignment.value?.workspace)
  // 同一安装的两个渲染模式可以有相同的附件编号，不能共享清单或旧选择。
  const currentLocalMods = computed(() => {
    const target = selectedImporter.value
    return target?.taskId && workspace.value ? localModsByTask.value[`${target.gameId}:${target.taskId}:${workspace.value}`] ?? [] : []
  })
  const stats = computed(() => computeWorkspaceStats({
    games: games.value,
    gameEntries: gameEntries.value,
    migotoSnapshot: migotoSnapshot.value,
    selectedEntry: selectedEntry.value,
    workspace: workspace.value,
    localMods: currentLocalMods.value,
  }))
  return {
    selectedGameId,
    gameEntries,
    selectedEntry,
    assignment,
    assignmentIssue,
    native,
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
