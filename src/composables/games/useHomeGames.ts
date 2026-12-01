import { handledFailure } from '@/diagnostics/operations'
import type { GameResource, HomeGames, IpcFailure } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'

type HomeGameChange = 'add' | 'select' | 'remove'

function checkedReply<T extends GameResource[] | HomeGames>(reply: T | IpcFailure | null): T | null {
  // 保留结构化故障供诊断；空回执不是宿主报告的错误，仍由调用方提示。
  if (reply && 'error' in reply) throw reply
  return reply
}

export function useHomeGames() {
  const bridge = import.meta.client ? window.ssmt4Desktop : undefined
  const t = useUiText()
  const games = ref<GameResource[]>([])
  const saved = ref<HomeGames>({ ids: [], selected: null })
  // 桌面首次读取结束前不展示系统图；浏览器没有资源桥，可立即回退。
  const loaded = ref(!bridge)
  const workspace = useState<string | null>('dock-workspace', () => null)
  const busy = ref(false)
  const failure = ref('')
  // 资源登记表的顺序可能随更新而变，启动栏始终按个人配置里的顺序显示。
  const pinned = computed(() => {
    const byId = new Map(games.value.map(game => [game.id, game]))
    return saved.value.ids.flatMap(id => byId.get(id) ?? [])
  })
  // 每次启动优先打开 Dock 中首个带背景的工作区；同一会话内切页保留手动选择。
  const current = computed(() => pinned.value.find(game => game.id === workspace.value)
    ?? pinned.value.find(game => game.hasBackground) ?? pinned.value[0])

  async function refresh() {
    // 进入首页或游戏库都会读取最新登记，写入期间避免用旧快照覆盖结果。
    if (!bridge || busy.value) return
    busy.value = true
    try {
      const [catalogReply, selectionReply] = await Promise.all([bridge.gameResources.list(), bridge.homeGames()])
      const catalog = checkedReply(catalogReply)
      const selection = checkedReply(selectionReply)
      if (!catalog || !selection) { failure.value = 'game.library.readFailed'; return }
      games.value = catalog
      saved.value = selection
      failure.value = ''
    } catch (cause) {
      // 任一读取失败时保留最后的完整快照，不能把失败误认为用户清空了首页。
      failure.value = handledFailure('home_read', cause, 'game.library.readFailed')
    } finally {
      loaded.value = true
      busy.value = false
    }
  }

  function updateWorkspace(action: HomeGameChange, id: string) {
    // 添加前要记住当前工作区，避免新图标改变自动选择；移除其他游戏不改变工作区。
    if (action === 'add') workspace.value = current.value?.id ?? null
    else if (action === 'select') workspace.value = id
    else if (action === 'remove' && workspace.value === id) workspace.value = null
  }

  async function change(action: HomeGameChange, id: string) {
    if (!bridge || busy.value) return false
    busy.value = true
    const fallback = 'game.home.saveFailed'
    try {
      const selection = checkedReply(await bridge.homeGames(action, id))
      if (!selection) throw new Error(fallback)
      // 只有成功写盘的回执才能改变会话中的工作区。
      updateWorkspace(action, id)
      saved.value = selection
      return true
    } catch (cause) {
      const message = handledFailure('home_save', cause, { notice: fallback, gameId: id, phase: action })
      showNotification('error', t('game.library.workspaceManager'), t(message))
      return false
    } finally {
      busy.value = false
    }
  }
  onMounted(refresh)
  useFeedbackNotice(() => failure.value ? {
    type: 'error', title: t('game.library.title'), text: t(failure.value),
    action: { label: t('game.common.retry'), run: refresh, disabled: () => busy.value },
  } : undefined)
  return { available: Boolean(bridge), loaded, games, pinned, current, busy, failure, refresh, change }
}
