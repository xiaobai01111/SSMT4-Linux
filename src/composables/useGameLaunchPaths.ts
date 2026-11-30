import { handledFailure, pollRecovered } from '@/diagnostics'
import type { GameInstallStatus } from '@/desktop'
import type { GameRuntime } from '@/game-settings/runtime'

type Input = { gameId?: string, installation?: GameInstallStatus['installed'], executable: string, mode: GameRuntime['mode'] }

export function useGameLaunchPaths(input: () => Input) {
  const paths = shallowRef<{ executable: string, cwd: string }>()
  const bridge = window.ssmt4Desktop?.gameProfiles

  // 自动路径只是宿主给出的显示值，不写回草稿或保存快照。
  watch(input, ({ gameId, installation, executable, mode }, _, onCleanup) => {
    paths.value = undefined
    // 离线安装不能提供默认入口；手动指定的主程序仍可单独解析。
    if (!bridge || !gameId || (!executable && !installation?.online)) return
    let current = true
    // 只请求决定自动路径的字段；未完成的旧查询不能覆盖切换后的路径。
    const timer = window.setTimeout(async () => {
      try {
        const reply = await bridge.paths(gameId, JSON.stringify({ launch: { executable }, runtime: { mode } }))
        if (!current) return
        if ('error' in reply) throw reply
        paths.value = reply.value
        pollRecovered('game_preview', { gameId, phase: 'paths' })
      } catch (cause) {
        if (current) handledFailure('game_preview', cause, { notice: 'game.launch.previewFailed', gameId, phase: 'paths', polling: true })
      }
    }, 200)
    onCleanup(() => { current = false; window.clearTimeout(timer) })
  }, { immediate: true })
  return paths
}
