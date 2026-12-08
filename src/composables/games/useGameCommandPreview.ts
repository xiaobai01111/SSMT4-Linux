import { handledFailure, pollRecovered } from '@/diagnostics/operations'
import { gameErrorKey } from '@/features/games/error'
import type { GameLaunch } from '@/features/games/launch'
import type { GameRuntime } from '@/features/games/runtime'

type Input = { gameId?: string, target?: object | null, blocked?: string, launch: GameLaunch, runtime: GameRuntime }

const fallback = 'game.launch.previewFailed'

function browserPreview({ executable, args, cwd, prefix }: GameLaunch) {
  if (!executable) return ''
  const parent = executable.includes('/') ? executable.slice(0, executable.lastIndexOf('/')) || '/' : '.'
  const directories: Record<string, string> = { GAME_DIR: cwd || parent, PREFIX: prefix }
  // 预览页没有本地运行时，保留需要宿主解析的占位符。
  const expanded = args.replace(/%command%|\$\{(GAME_DIR|PREFIX)\}/g, (token, key) => key ? directories[key] || token : executable)
  return (args.includes('%command%') ? expanded : `${executable} ${expanded}`).trim()
}

export function useGameCommandPreview(input: () => Input) {
  const command = ref(''), error = ref(''), pending = ref(false)
  // 网页预览沿用输入文本，桌面预览交给启动器同一套路径与参数解析。
  const bridge = window.ssmt4Desktop?.gameProfiles

  async function preview(id: string, json: string, current: () => boolean) {
    // 传输失败只影响预览，用户仍可保留或另存当前草稿。
    try {
      const reply = await bridge!.preview(id, json)
      if (!current()) return
      if ('error' in reply) throw reply
      command.value = reply.value.command
      pollRecovered('game_preview', { gameId: id })
    } catch (cause) {
      if (current()) error.value = handledFailure('game_preview', cause, { notice: gameErrorKey(cause) ?? fallback, gameId: id, polling: true })
    } finally { if (current()) pending.value = false }
  }

  const request = computed(() => {
    const { gameId, target, blocked, launch, runtime } = input()
    // 安装或外部登记晚于配置到达时，也要重新解析默认入口及前缀。
    return { gameId, target, blocked, json: blocked ? '' : JSON.stringify({ launch, runtime }) }
  })

  watch(request, ({ gameId, blocked, json }, _, onCleanup) => {
    command.value = ''; error.value = ''; pending.value = false
    if (blocked) return
    if (!bridge || !gameId) {
      command.value = browserPreview(input().launch)
      return
    }
    // 合并连续输入，旧游戏及旧草稿的回执不得覆盖当前预览。
    pending.value = true
    let current = true
    const timer = window.setTimeout(() => void preview(gameId, json, () => current), 200)
    onCleanup(() => { current = false; window.clearTimeout(timer) })
  }, { immediate: true })

  return { command, error, pending }
}
