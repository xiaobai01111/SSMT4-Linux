import { handledFailure, pollRecovered } from '@/diagnostics/operations'
import type { GameInstallStatus } from '@/desktop/bridge'
import { gameErrorKey } from '@/features/games/error'
import { declaredRuntimeMode, type GameRuntime } from '@/features/games/runtime'

type Input = { gameId?: string, installation?: GameInstallStatus['installed'], imported?: GameInstallStatus['imported'],
  executable: string, prefix?: string, mode: GameRuntime['mode'], compareOnly?: boolean }

export function useGameLaunchPaths(input: () => Input | undefined) {
  const request = computed(input)
  const paths = shallowRef<{ executable: string, cwd: string }>()
  const failed = ref(false)
  const bridge = window.ssmt4Desktop?.gameProfiles

  const candidate = computed(() => {
    const { imported, executable, mode } = request.value ?? {}
    // 发行商启动器与本体本来就不同。独立导入的 root 和 entry 已由宿主核验。
    if (!imported || imported.associated || imported.prefixLauncher || imported.state !== 'ready' || !executable) return
    const registered = `${imported.root}/${imported.entry}`
    if (executable !== registered && executable !== imported.entry) return { custom: executable, registered, native: mode !== undefined && declaredRuntimeMode(mode)?.protocol === 'native' }
  })
  const conflict = computed(() => {
    // 等待真实路径，避免把任务目录映射或其他指向同一入口的软链接误报为冲突。
    if (!candidate.value || (!paths.value && !failed.value)) return
    if (paths.value?.executable !== candidate.value.registered) return { ...candidate.value, unresolved: failed.value }
  })

  // 自动路径只是宿主给出的显示值，不写回草稿或保存快照。
  watch(request, (target, _, onCleanup) => {
    paths.value = undefined
    failed.value = false
    if (!target || (target.compareOnly && !candidate.value)) return
    const { gameId, installation, imported, executable, prefix, mode } = target
    // 绑定失效时不回退到正文或旧手动路径；普通受管状态仍允许解析独立手动路径。
    // 已保存的模式不匹配时，允许宿主按新草稿重新核验原入口。
    if (!bridge || !gameId || (imported ? !['ready', 'runtimeMismatch'].includes(imported.state) : !executable && !installation?.online)) return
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
        if (!current) return
        failed.value = true
        handledFailure('game_preview', cause, { notice: gameErrorKey(cause) ?? 'game.launch.previewFailed',
          gameId, phase: 'paths', polling: true })
      }
    }, 200)
    onCleanup(() => { current = false; window.clearTimeout(timer) })
  }, { immediate: true })
  return { paths, conflict }
}
