import { handledFailure, pollRecovered } from '@/diagnostics/operations'
import type { Ref } from 'vue'
import type { GameResource } from '@/desktop/bridge'
import type { GameInfo } from '@/features/games/info'
import { profileDefaults, profileKey, readDesktopProfile, readProfile } from '@/features/games/profile'

async function readSavedInfo(game: GameResource) {
  // 缺省名称由界面取当前资源登记，资源改名后仍能显示新名称。
  const defaults = profileDefaults(game.id, '')
  const profile = await readDesktopProfile(game.id, defaults) ?? readProfile(profileKey(game.id), defaults)
  return profile.info
}

export function useSavedGameInfo(games?: Ref<GameResource[]>) {
  // 共享渲染器内的已保存外观，草稿及启动配置留在编辑器中。
  const saved = useState<Record<string, GameInfo | undefined>>('saved-game-info', () => ({}))
  const infoFor = (game?: GameResource) => game && saved.value[profileKey(game.id)]
  const name = (game: GameResource) => infoFor(game)?.displayName.trim() || game.name

  function publish(game: GameResource, info: GameInfo) {
    // 拷贝字符串和开关，后续编辑同一份草稿时不会改变已发布的外观。
    saved.value[profileKey(game.id)] = { ...info }
  }

  async function load(game: GameResource) {
    if (infoFor(game)) return
    // 读取失败保持登记外观，下次刷新列表时可重试。
    const context = { gameId: game.id, phase: 'appearance' }
    const info = await readSavedInfo(game).then(value => {
      pollRecovered('profile_read', context)
      return value
    }).catch(cause => {
      handledFailure('profile_read', cause, { ...context, notice: 'game.profile.readFailed', polling: true })
    })
    // 加载途中成功保存的新快照优先，迟到的读取结果应直接丢弃。
    if (info && !infoFor(game)) publish(game, info)
  }

  // 工作区和游戏库优先复用已解析的外观，初次见到的游戏再读配置。
  if (games) watch(games, catalog => catalog.forEach(load), { immediate: true })
  return { infoFor, name, publish }
}
