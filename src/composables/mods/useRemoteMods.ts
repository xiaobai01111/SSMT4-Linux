import type { ComputedRef } from 'vue'
import { configPublicationNotice, configReadOnlyNotice, handledFailure, storageVolumeNotice } from '@/diagnostics/operations'
import type { IpcFailure } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import type { ModWorkspace } from '@/features/mods/migoto'
import type { GameModSummary, RemoteModBridge, RemoteModDetails, RemoteModItem, RemoteModPage, RemoteModProvider, RemoteModSites } from '@/features/mods/model'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

// 保留结构化错误作为 cause，让公共反馈能沿用宿主的诊断编号。
function unwrap<T>(reply: T | IpcFailure): T {
  if (reply && typeof reply === 'object' && 'error' in reply)
    throw new Error(String(reply.error), { cause: reply })
  return reply
}

// 附件选择只负责提交，任务离开页面后仍由下载中心跟踪。
export function useRemoteMods(
  selected: ComputedRef<GameModSummary | undefined>, workspace: ComputedRef<ModWorkspace | undefined>, verifyTarget: () => Promise<boolean>,
) {
  const bridge = import.meta.client ? window.ssmt4Desktop?.remoteMods : undefined
  const t = useUiText()
  const jobs = useVersionJobsStore()
  const hasRemoteBridge = Boolean(bridge)
  const remoteSites = shallowRef<RemoteModSites>()
  const remoteProvider = ref<RemoteModProvider>()
  const remoteCatalog = shallowRef<RemoteModPage>()
  // 附件详情与目录分开读取：一张目录卡片可以有多个可下载文件。
  const remoteDetails = shallowRef<{ item: RemoteModItem, details: RemoteModDetails }>()
  const remoteLoading = ref(false)
  const remoteActionBusy = ref(false)
  // 目录请求可在换游戏后仍返回，用修订号阻断旧回执。
  let revision = 0

  // 未识别的宿主错误保留原文；配置发布警告按错误码呈现。
  function report(cause: unknown, gameId: string, { fallback, notice, published }: {
    fallback: string, notice?: string, published?: boolean
  }) {
    const localized = notice ?? storageVolumeNotice(cause)
    const message = handledFailure('migoto_read', cause, {
      gameId, notice: localized ?? (cause instanceof Error && cause.cause ? cause.message : t(fallback)),
    })
    showNotification(published ? 'warning' : 'error', t('mods.remote.title'), localized ? t(message) : message)
  }

  async function refreshRemoteMods(query: string, page: number, provider = remoteProvider.value) {
    const game = selected.value?.game.id
    if (!bridge || !game) return
    const request = ++revision
    remoteLoading.value = true
    // 翻页期间不保留旧条目，避免把新页码与旧附件操作混用。
    if (remoteProvider.value !== provider) remoteDetails.value = undefined
    remoteCatalog.value = undefined
    // 每轮都复核来源配置；资源同步后不必离开页面即可发现新来源。
    try {
      await readCatalog(bridge, { game, query, page, request, provider })
    } catch (cause) {
      if (request === revision) report(cause, game, { fallback: 'mods.remote.fetchFailed' })
    } finally {
      if (request === revision) remoteLoading.value = false
    }
  }

  async function readCatalog(api: RemoteModBridge, { game, query, page, request, provider }: {
    game: string, query: string, page: number, request: number, provider?: RemoteModProvider
  }) {
    // 没有 API 来源时照常展示原站，换游戏后不得写入旧站点或目录。
    const sites = unwrap<RemoteModSites>(await api.sources(game))
    if (request !== revision) return
    remoteSites.value = sites
    const source = (sites.providers.find(candidate => candidate.id === provider) ?? sites.providers[0])?.id
    // 同步可能移除原来源。同一数字附件在不同来源不能共用原选择。
    if (remoteProvider.value !== source) remoteDetails.value = undefined
    remoteProvider.value = source
    // 原站入口不依赖目录 API，因此没有目录来源时仍保留网站链接。
    if (!source) return
    const catalog = unwrap<RemoteModPage>(await api.catalog(game, source, query, page))
    if (request === revision) remoteCatalog.value = catalog
  }

  // 附件查询和入队提交互斥，避免一次点击打开多个选择器或重复提交。
  async function inspectRemoteMod(item: RemoteModItem) {
    const game = selected.value?.game.id
    const provider = remoteProvider.value
    if (!bridge || !game || !provider || !workspace.value || remoteActionBusy.value) return
    const request = revision
    const selection = attachmentRevision
    remoteActionBusy.value = true
    try {
      const details = unwrap<RemoteModDetails>(await bridge.details(game, provider, item.id))
      if (request === revision && selection === attachmentRevision) remoteDetails.value = { item, details }
    } catch (cause) {
      if (request === revision) report(cause, game, { fallback: 'mods.remote.fetchFailed' })
    } finally {
      remoteActionBusy.value = false
    }
  }

  async function downloadRemoteMod(file: number, grant?: string) {
    // 固定提交时的安装任务；迟到的回执不能关闭另一个附件选择。
    const target = selected.value?.importer
    const task = target?.taskId
    const selection = remoteDetails.value
    const provider = remoteProvider.value
    if (!bridge || !task || !workspace.value || !selection || !provider || remoteActionBusy.value) return
    const game = target.gameId
    remoteActionBusy.value = true
    try {
      if (!await verifyTarget() || remoteDetails.value !== selection) return
      // 许可只转交给下载中心，不留在工作区；提交失败由下载中心统一通知。
      const job = await jobs.enqueueRemoteMod(game, task, workspace.value, provider, selection.item.id, file, selection.item.name, grant)
      if (job && remoteDetails.value === selection) remoteDetails.value = undefined
    } finally {
      remoteActionBusy.value = false
    }
  }

  // 只更新已选来源的账号状态，避免保存密钥时重置当前目录。
  function showCredentialConfigured(game: string, provider: RemoteModProvider, configured: boolean | null) {
    const sites = remoteSites.value
    if (!sites || game !== selected.value?.game.id) return
    const providers = sites.providers.map(source =>
      source.id === provider && source.account ? { ...source, account: { ...source.account, configured } } : source)
    remoteSites.value = { ...sites, providers }
  }

  async function updateCredential(provider: RemoteModProvider, token: string | null) {
    const game = selected.value?.game.id
    const source = remoteSites.value?.providers.find(candidate => candidate.id === provider)
    if (!bridge || !game || remoteActionBusy.value || !source?.account || source.account.configured === null) return
    remoteActionBusy.value = true
    try {
      const configured = unwrap<boolean>(await bridge.credential(game, provider, token))
      showCredentialConfigured(game, provider, configured)
    } catch (cause) {
      const published = configPublicationNotice(cause)
      if (published) {
        const actual = await bridge.sources(game).catch(() => null)
        const current = actual && !('error' in actual) ? actual.providers.find(site => site.id === provider) : undefined
        showCredentialConfigured(game, provider, current?.account?.configured ?? null)
      }
      const refused = configReadOnlyNotice(cause)
      if (published || refused || game === selected.value?.game.id)
        report(cause, game, { fallback: 'mods.remote.credentialFailed', notice: published ?? refused, published: Boolean(published) })
      if (refused) return 'read-only' as const
    } finally {
      remoteActionBusy.value = false
    }
  }

  // 同一款游戏改派加载器或重装后仍可浏览目录，但旧附件及迟到的详情不能交给新目标。
  let attachmentRevision = 0
  watch([workspace, () => selected.value?.importer?.taskId], () => {
    attachmentRevision++
    remoteDetails.value = undefined
  }, { flush: 'sync' })

  // 同步清空状态，先于子组件发起新游戏的目录查询。
  watch(() => selected.value?.game.id, () => {
    revision++
    remoteLoading.value = false
    remoteDetails.value = undefined
    remoteCatalog.value = undefined
    remoteSites.value = undefined
  }, { flush: 'sync' })
  return {
    hasRemoteBridge, remoteSites, remoteProvider, remoteCatalog, remoteDetails, remoteLoading, remoteActionBusy,
    refreshRemoteMods, inspectRemoteMod, downloadRemoteMod, updateCredential,
    closeRemoteDetails() { remoteDetails.value = undefined },
  }
}
