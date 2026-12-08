import { handledFailure } from '@/diagnostics/operations'
import { gameErrorKey } from '@/features/games/error'
import type { GameProfile } from '@/features/games/profile'
import type { MigotoCheckResult, MigotoSnapshot } from '@/features/mods/migoto'

type Input = { gameId: string, profile: GameProfile, importer: MigotoSnapshot['importers'][number], publication?: number }

export function useMigotoCheck(input: () => Input | undefined, automatic = false) {
  const bridge = window.ssmt4Desktop?.gameProfiles
  const available = Boolean(bridge?.migotoCheck)
  const result = shallowRef<MigotoCheckResult>()
  const failure = ref(''), pending = ref(false)
  const needsRecheck = ref(false)
  const request = computed(input)
  let revision = 0

  async function check() {
    const target = request.value
    if (!target || !bridge?.migotoCheck) return
    // 手动重试也要废弃上次回执，即便启动草稿和导入器都没有改变。
    const ticket = ++revision
    pending.value = true
    result.value = undefined
    failure.value = ''
    needsRecheck.value = false
    try {
      const reply = await bridge.migotoCheck(target.gameId, JSON.stringify(target.profile))
      if (ticket !== revision) return
      // 宿主的错误回执不是依赖检查未通过；前者需要保留诊断编号。
      if ('error' in reply) throw reply
      result.value = reply.value
    } catch (cause) {
      if (ticket === revision) failure.value = handledFailure('migoto_read', cause, { notice: gameErrorKey(cause) ?? 'migoto.check.failed', gameId: target.gameId })
    } finally {
      if (ticket === revision) pending.value = false
    }
  }

  // 编辑启动配置、更换依赖或离开时，旧请求不能恢复确认按钮，也不能回填结果。
  watch(request, (target, previous) => {
    if (target?.publication === undefined || previous?.publication === undefined) needsRecheck.value = false
    else if (target.publication !== previous.publication) needsRecheck.value = true
    ++revision
    pending.value = false
    result.value = undefined
    // 自动开启对话框立即检查，管理页则由用户决定何时检查已保存的配置。
    failure.value = ''
    if (automatic) void check()
  }, { immediate: true, deep: true, flush: 'sync' })
  // 已卸载的对话框不能被尚未返回的宿主请求更新。
  onScopeDispose(() => { ++revision })
  return { available, result, failure, pending, needsRecheck, check }
}
