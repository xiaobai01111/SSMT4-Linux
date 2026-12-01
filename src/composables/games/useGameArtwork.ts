import { handledFailure } from '@/diagnostics/operations'
import type { GameResource } from '@/desktop/bridge'

type Role = 'icon' | 'background'
// 同一资源快照内按图像用途复用读取，页面卸载后旧快照和图片可一起释放。
const images = new WeakMap<GameResource, Partial<Record<Role, Promise<string | null>>>>()

function load(game: GameResource, role: Role) {
  const cached = images.get(game) ?? {}
  images.set(game, cached)
  // 读图失败时保留游戏条目，图标改用名称首字，背景回到主页默认图。
  const bridge = window.ssmt4Desktop?.gameResources
  return cached[role] ??= bridge?.artwork(game.id, role).then(reply => {
    if (reply !== null && typeof reply !== 'string') throw reply
    return reply
  }).catch(cause => {
    handledFailure('game_artwork', cause, { notice: 'game.library.artworkReadFailed', gameId: game.id, phase: role })
    return null
  }) ?? Promise.resolve(null)
}

export function useGameArtwork(game: () => GameResource | undefined, role: Role) {
  const src = ref<string | null>()
  watch(game, async (item, previous, onCleanup) => {
    // 刷新时保留已显示且版次相同的图像；上次失败的读取会在新快照中重试。
    if (src.value && item && previous?.id === item.id && previous.revision === item.revision) return
    // 快速切换或离开页面时，晚到的上一张背景不能覆盖当前游戏。
    let active = true
    onCleanup(() => { active = false })
    if (!item || (role === 'background' && !item.hasBackground)) {
      src.value = undefined
      return
    }
    // null 表示正在读图，不能把等待误判为缺少背景而插入默认图。
    src.value = null
    const url = await load(item, role)
    if (active) src.value = url ?? undefined
  }, { immediate: true })
  return src
}

export function useGameImage(
  game: () => GameResource | undefined, role: Role, overrides: () => (string | undefined)[],
) {
  const original = useGameArtwork(game, role)
  const failed = shallowRef(new Set<string>())
  const candidates = computed(() => [...overrides(), original.value])
  const source = computed(() => candidates.value.find(url => url && !failed.value.has(url)) || undefined)
  // 配置或原始资源变化时重新尝试。同一地址出现在多个候选中也只加载一次。
  watch(candidates, () => { failed.value = new Set() })

  function fallback(event: Event) {
    const url = (event.currentTarget as HTMLImageElement).getAttribute('src')
    // 旧元素的错误事件不能让新的候选图被跳过。
    if (url && url === source.value) failed.value = new Set([...failed.value, url])
  }

  return { source, fallback }
}
