import type { DownloadJob, GameInstallStatus } from '@/desktop/bridge'
import { gameMaintenanceSample, gameMaintenanceState, readGameInstallStatus, type GameInstallStatusRead } from '@/features/games/maintenance'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

export function useGameInstallStatus(gameId: () => string | undefined) {
  const jobs = useVersionJobsStore()
  const status = shallowRef<GameInstallStatus | null>(null)
  const reading = ref(false), readError = ref('')
  let revision = 0, disposed = false, timer: number | undefined
  let observingUpdate = false

  function apply(result: GameInstallStatusRead) {
    // 外部更新期间暂时读不到宿主，仍继续查询；通信中断不是工作终止。
    if (result.status) {
      observingUpdate = [result.status.externalUpdate?.phase, result.status.repair?.phase]
        .some(phase => phase === 'checking' || phase === 'applying')
    }
    status.value = result.status
    readError.value = result.error
    reading.value = false
  }

  // 后台发布的同游戏快照比同一时刻尚未交付的前台请求更新。
  watch(gameMaintenanceSample, sample => {
    if (!sample || sample.gameId !== gameId()) return
    clearTimeout(timer)
    revision++
    apply(sample.result)
  }, { flush: 'sync' })

  async function refresh(expected = gameId()) {
    // 已离开的页面、旧 Dock 和延迟到达的操作回执，都不能发起新游戏的查询。
    if (disposed || expected !== gameId()) return
    clearTimeout(timer)
    const token = ++revision
    reading.value = true
    // 已受理的维护有唯一轮询者；前台只等待同一次读，避免以旧回执覆盖终态。
    const owned = expected ? gameMaintenanceState.get(expected) : undefined
    if (owned) { await owned(); return }
    const result = await readGameInstallStatus(expected)
    if (token !== revision || gameId() !== expected || (expected && gameMaintenanceState.get(expected))) return
    apply(result)
    // 非本窗口发起的操作仍显示在前台，其终态不会触发通知。
    if (observingUpdate || result.status?.maintenance?.phase === 'running') timer = window.setTimeout(() => void refresh(expected), 1000)
  }

  watch(gameId, () => {
    // 新游戏在读取期间没有任何可操作的旧快照。
    observingUpdate = false
    status.value = null
    readError.value = ''
    void refresh()
  }, { immediate: true })
  const belongs = (job: DownloadJob) => job.kind === 'game' && 'gameId' in job && job.gameId === gameId()
  // 瞬时完成的任务可能只在历史首屏出现；阶段切换和每次字节增加则不重读清单。
  watch([() => jobs.active.find(belongs)?.jobId, () => jobs.history.find(belongs)?.jobId], () => void refresh())
  const focus = () => void refresh()
  onMounted(() => window.addEventListener('focus', focus))
  onBeforeUnmount(() => {
    disposed = true; revision++
    clearTimeout(timer)
    window.removeEventListener('focus', focus)
  })
  return { status, reading, readError, refresh }
}
