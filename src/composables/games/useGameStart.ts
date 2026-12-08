import { handledFailure, pollRecovered } from '@/diagnostics/operations'
import type { GameResource, GameSession } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import { gameErrorKey } from '@/features/games/error'
import { formatGameCaptureWarning, type GameCaptureWarning } from '@/shared/diagnostics/game-capture-warning'
const unavailable = 'game.launch.startFailed'
type LaunchTarget = Pick<GameResource, 'id' | 'name'>

// 主程序路径只用于判断启动入口是否可见，真正路径与可执行权限交由宿主核实。
function usesCustomExecutable(value: unknown) {
  const profile = value as { launch?: { executable?: unknown } } | null
  const path = profile?.launch?.executable
  return typeof path === 'string' && path.startsWith('/')
}

export function useGameStart(game: () => LaunchTarget | undefined, editing: () => boolean) {
  const t = useUiText()
  const gameId = () => game()?.id
  const desktop = import.meta.client ? window.ssmt4Desktop?.gameProfiles : undefined
  const configured = ref(false)
  // 防止 IPC 等待期间的重复点击；游戏是否运行、能否终止只看 Rust 的回执。
  const launches = useState<string[]>('game-launch-requests', () => [])
  const stops = useState<string[]>('game-stop-requests', () => [])
  const launching = computed(() => launches.value.includes(gameId() ?? ''))
  const stopping = computed(() => stops.value.includes(gameId() ?? ''))
  // 令牌只对当前选择有效，不按游戏缓存可终止的旧会话。
  const session = shallowRef<GameSession | null>(null)
  const sessionError = ref('')
  const focusRevision = ref(0)
  const phase = computed<GameSession['phase'] | 'unavailable' | 'checking'>(() => {
    const observed = session.value?.phase
    // 请求已经发出但宿主还未发布阶段时，按钮也不能接受第二次点击。
    if (stopping.value && observed !== 'finishing') return 'stopping'
    if (launching.value && (!observed || observed === 'idle')) return 'starting'
    return observed ?? (sessionError.value ? 'unavailable' : 'checking')
  })
  useFeedbackNotice(() => !editing() && phase.value === 'unavailable' ? {
    type: 'error', title: game()?.name || t('game.launch.statusUnavailable'), text: t(sessionError.value),
  } : undefined)

  watch([gameId, launching, stopping, focusRevision], ([id], [previousId], onCleanup) => {
    // 切换游戏后同步撤下旧令牌，等新游戏的宿主回执才允许点击。
    session.value = null
    if (id !== previousId) sessionError.value = ''
    if (!desktop || !id) return
    let current = true, timer: number | undefined
    onCleanup(() => {
      current = false
      window.clearTimeout(timer)
    })
    const refresh = async () => {
      try {
        // 旧请求可迟于切换结束，不应用其阶段或错误。
        const reply = await desktop.session(id)
        if (!current) return
        if ('error' in reply) throw reply
        session.value = reply.value
        sessionError.value = ''
        pollRecovered('game_session', { gameId: id })
      } catch (cause) {
        if (!current) return
        session.value = null
        sessionError.value = handledFailure('game_session', cause, { notice: 'game.launch.readStatusFailed', gameId: id, polling: true })
      }
      // 未知不是空闲；等宿主确认空闲才停止轮询。
      if (session.value?.phase !== 'idle' || launching.value || stopping.value) timer = window.setTimeout(refresh, 1000)
    }
    void refresh()
  }, { immediate: true, flush: 'sync' })
  // 空闲时不持续启动查询助手；重新获得焦点会检查其他窗口发起的启动。
  const onFocus = () => { focusRevision.value++ }
  onMounted(() => { if (desktop) window.addEventListener('focus', onFocus) })
  onBeforeUnmount(() => window.removeEventListener('focus', onFocus))

  watch([gameId, editing], ([id, open], _, onCleanup) => {
    if (!desktop) return
    configured.value = false
    if (!id || open) return
    let current = true
    onCleanup(() => { current = false })
    // 关闭设置时重读已保存配置，取消操作不会使未保存的主程序进入启动按钮。
    void desktop.read(id).then(reply => {
      if (!current) return
      if ('error' in reply) throw reply
      configured.value = usesCustomExecutable(reply.value)
      pollRecovered('profile_read', { gameId: id })
    }).catch(cause => {
      if (current) handledFailure('profile_read', cause, { notice: 'game.profile.readFailed', gameId: id, polling: true })
    })
  }, { immediate: true, flush: 'sync' })

  // 晚到的回执仍标记发起操作时的游戏，不能取当前选中的名称。
  function notifyFailure(action: 'game_launch' | 'game_stop', target: LaunchTarget, failure: { cause: unknown, notice: string }) {
    const notice = gameErrorKey(failure.cause) ?? failure.notice
    const message = handledFailure(action, failure.cause, { notice, gameId: target.id })
    showNotification('error', target.name, t(message))
  }

  function notifyCaptureWarning(name: string, warnings: GameCaptureWarning[] | undefined) {
    // 日志是否完整不取决于退出状态；采集告警不能覆盖业务错误。
    const text = formatGameCaptureWarning(warnings, t)
    if (text) showNotification('warning', name, { text, logKey: 'game.capture.warning' })
  }

  async function start(jobId?: string) {
    const target = game()
    if (!desktop || !target || phase.value !== 'idle') return
    if (jobId !== undefined && !desktop.launchPublisher) return
    const { id, name } = target
    launches.value.push(id)
    try {
      const reply = jobId === undefined ? await desktop.launch(id) : await desktop.launchPublisher(id, jobId)
      if ('error' in reply) notifyFailure('game_launch', target, { cause: reply, notice: reply.error })
      notifyCaptureWarning(name, ('error' in reply ? reply : reply.value).captureWarnings)
    } catch (cause) {
      notifyFailure('game_launch', target, { cause, notice: unavailable })
    } finally {
      launches.value = launches.value.filter(game => game !== id)
    }
  }

  async function stop() {
    const target = game()
    const observed = session.value
    if (!desktop || !target || phase.value !== 'running' || observed?.phase !== 'running') return
    const { id } = target
    // 在发送请求前保留当前令牌；下一次选择变化不会改写已发出的请求。
    stops.value.push(id)
    try {
      const reply = await desktop.stop(id, observed.token)
      if ('error' in reply) notifyFailure('game_stop', target, { cause: reply, notice: reply.error })
    } catch (cause) {
      notifyFailure('game_stop', target, { cause, notice: 'game.launch.stopFailed' })
    } finally {
      stops.value = stops.value.filter(game => game !== id)
    }
  }

  return { available: Boolean(desktop), publisherAvailable: Boolean(desktop?.launchPublisher),
    configured, phase, start: () => start(), startPublisher: (jobId: string) => start(jobId), stop }
}
