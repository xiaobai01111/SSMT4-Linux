import { handledFailure, pollRecovered } from '@/diagnostics/operations'
import type { GameInstallStatus } from '@/desktop/bridge'
import { gameErrorKey } from '@/features/games/error'
import type { GameRuntime } from '@/features/games/runtime'

type Input = { gameId?: string, installation?: GameInstallStatus['installed'], imported?: GameInstallStatus['imported'],
  executable: string, prefix?: string, mode: GameRuntime['mode'] }

export function useGameLaunchPaths(input: () => Input) {
  const paths = shallowRef<{ executable: string, cwd: string }>()
  const bridge = window.ssmt4Desktop?.gameProfiles

  // 自动路径只是宿主给出的显示值，不写回草稿或保存快照。
  watch(input, ({ gameId, installation, imported, executable, prefix, mode }, _, onCleanup) => {
    paths.value = undefined
    // 绑定失效时不回退到正文或旧手动路径；普通受管状态仍允许解析独立手动路径。
    if (!bridge || !gameId || (imported ? imported.state !== 'ready' : !executable && !installation?.online)) return
    let current = true
    // 只请求决定自动路径的字段；未完成的旧查询不能覆盖切换后的路径。
    const timer = window.setTimeout(async () => {
      try {
        const reply = await bridge.paths(gameId, JSON.stringify({ launch: { executable, prefix }, runtime: { mode } }))
        if (!current) return
        if ('error' in reply) throw reply
        paths.value = reply.value
        pollRecovered('game_preview', { gameId, phase: 'paths' })
      } catch (cause) {
        if (current) handledFailure('game_preview', cause, { notice: gameErrorKey(cause) ?? 'game.launch.previewFailed',
          gameId, phase: 'paths', polling: true })
      }
    }, 200)
    onCleanup(() => { current = false; window.clearTimeout(timer) })
  }, { immediate: true })
  return paths
}
