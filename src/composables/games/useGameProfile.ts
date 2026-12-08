import { BrowserSaveUnprotected, writeDraftStorage } from '@/features/storage/browser'
import { configPublicationNotice, configReadOnlyNotice, handledFailure } from '@/diagnostics/operations'
import { gameErrorKey } from '@/features/games/error'
import type { GameResource } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import { parseProfile, profileDefaults, profileFilename, profileKey, readDesktopProfile, readProfile, type GameProfile } from '@/features/games/profile'

export function useGameProfile(game: GameResource | undefined, showReceipt: (text: string, type?: 'info' | 'success') => void) {
  const defaults = () => profileDefaults(game?.id ?? '', game?.name ?? '')
  const key = profileKey(game?.id)
  const id = game?.id
  const bridge = import.meta.client && id ? window.ssmt4Desktop?.gameProfiles : undefined
  const t = useUiText()
  const draft = ref(defaults())
  // 已保存基线以文本固定，不随异步请求期间的编辑一同更新。
  const saved = ref<string | null>(null)
  const { publish } = useSavedGameInfo()
  const readNotice = ref<{ tone: 'error' | 'info', text: string }>()
  function notifyFailure(action: 'profile_save' | 'profile_import' | 'profile_copy', cause: unknown, notice: string) {
    showNotification('error', game?.name || t('game.settings.title'), t(handledFailure(action, cause, { notice, gameId: id })))
  }
  const loading = ref(false), saving = ref(false), loadFailed = ref(false)
  const serialized = computed(() => JSON.stringify(draft.value))
  // 比较规范化后的内容而不是对象引用：手动改回原值也应恢复「已同步」。
  const synchronized = computed(() => serialized.value === saved.value)
  const cleanup = ref<{ key: string, text: string }>()
  const cleanupStatus = ref('')
  const cleanupReadFailure = ref('')
  const refreshing = ref(false)
  // 清理可能部分写入；未重新核实磁盘上的开关前不能再保存。
  const saveBlocked = computed(() => refreshing.value || !!cleanupReadFailure.value)

  useFeedbackNotice(() => {
    const issue = cleanup.value
    if (!issue) return
    const readError = cleanupReadFailure.value
    const status = readError || cleanupStatus.value
    return {
      type: 'warning', title: game?.name || t('game.settings.title'), persistent: true,
      text: status ? `${t(issue.text)} ${t(status)}` : t(issue.text),
      action: readError ? {
        label: t('migoto.cleanup.refresh'), run: refreshCleanupStatus, disabled: () => refreshing.value,
      } : undefined,
    }
  })

  async function refreshCleanupStatus() {
    if (!id || !game || cleanup.value?.key !== 'migoto.cleanup.partial' || refreshing.value) return
    refreshing.value = true
    try {
      // 只更新已保存基线，不能用磁盘读回的值替换用户草稿。
      const profile = await readDesktopProfile(id, defaults()) ?? defaults()
      saved.value = JSON.stringify(profile)
      publish(game, profile.info)
      cleanupStatus.value = profile.launch.migotoEnabled ? 'migoto.cleanup.profileEnabled' : 'migoto.cleanup.profileDisabled'
      cleanupReadFailure.value = ''
    } catch (cause) {
      saved.value = null
      cleanupReadFailure.value = handledFailure('profile_read', cause, { notice: 'migoto.cleanup.statusUnavailable', gameId: id })
    } finally {
      refreshing.value = false
    }
  }

  async function handleSaveFailure(cause: unknown, fallback: string) {
    const key = gameErrorKey(cause)
    if (key !== 'migoto.cleanup.kept' && key !== 'migoto.cleanup.partial')
      return notifyFailure('profile_save', cause, configReadOnlyNotice(cause) ?? fallback)
    cleanup.value = { key, text: handledFailure('profile_save', cause, { notice: key, gameId: id }) }
    if (key === 'migoto.cleanup.partial') await refreshCleanupStatus()
  }

  function readLocal(asDraft = false) {
    // 旧配置可能含从未执行过的脚本。重新保存后才可作为启动输入。
    try {
      draft.value = readProfile(key, defaults())
      if (asDraft && !synchronized.value) readNotice.value = { tone: 'info', text: 'game.profile.legacyLoaded' }
      else {
        saved.value = serialized.value
        readNotice.value = undefined
      }
    } catch (cause) {
      // 浏览器草稿读取失败只提示错误，不把当前草稿记成已保存。
      readNotice.value = { tone: 'error', text: handledFailure('profile_read', cause, { notice: 'game.profile.localReadFailed', gameId: id }) }
    }
  }

  async function load() {
    if (loading.value) return
    // 首次读取之前使用默认快照，旧版草稿中的修改可以正确标记为未保存。
    saved.value = serialized.value
    if (!bridge || !id) return readLocal()
    loading.value = true
    try {
      const profile = await readDesktopProfile(id, defaults())
      loadFailed.value = false
      if (profile === null) return readLocal(true)
      draft.value = profile
      saved.value = serialized.value
      readNotice.value = undefined
    } catch (cause) {
      // 读取失败期间关闭编辑和保存，避免用默认值覆盖未读出的配置。
      loadFailed.value = true
      readNotice.value = { tone: 'error', text: handledFailure('profile_read', cause, { notice: 'game.profile.desktopReadFailed', gameId: id }) }
    } finally { loading.value = false }
  }

  async function store(payload: string) {
    // 已登记游戏写入应用的活动配置目录，未选游戏及网页预览使用原有本地键。
    if (bridge && id) {
      const reply = await bridge.save(id, payload)
      if (reply && 'error' in reply) return reply
      if (!reply || !('value' in reply)) throw new Error('未收到游戏配置保存回执')
      return 'protected' as const
    }
    try {
      await writeDraftStorage(key, payload)
      return 'protected' as const
    } catch (cause) {
      if (!(cause instanceof BrowserSaveUnprotected)) throw cause
      // 源已提交时不要重试，也不能把未受保护误报为普通保存成功。
      return 'unprotected' as const
    }
  }

  function acceptSaved(payload: string, info: GameProfile['info'], warning?: string) {
    saved.value = payload
    if (game) publish(game, info)
    readNotice.value = undefined
    if (warning) showNotification('warning', game?.name || t('game.settings.title'), t(warning))
    else showReceipt('game.profile.saved')
  }

  async function save() {
    if (saving.value || loading.value || loadFailed.value || saveBlocked.value) return
    cleanup.value = undefined
    cleanupStatus.value = ''
    // 在请求前同时冻结提交值与展示信息，不能提前发布正在编辑的新草稿。
    const payload = serialized.value
    const info = { ...draft.value.info }
    saving.value = true
    try {
      const reply = await store(payload)
      if (typeof reply !== 'string') {
        // 已发布的回执代表内容已替换，仍需保留持久化警告。
        const notice = configPublicationNotice(reply)
        if (!notice) return await handleSaveFailure(reply, reply.error)
        return acceptSaved(payload, info, handledFailure('profile_save', reply, { notice, gameId: id }))
      }
      acceptSaved(payload, info, reply === 'unprotected' ? 'dataRecovery.browserSaveUnprotected' : undefined)
    } catch (cause) {
      await handleSaveFailure(cause, bridge ? 'game.profile.desktopSaveFailed' : 'game.profile.localSaveFailed')
    } finally { saving.value = false }
  }

  function reset(section?: keyof GameProfile) {
    const fresh = defaults()
    // 只替换指定分组，保持其他组的未保存编辑。重置不更新已保存快照。
    draft.value = section ? { ...draft.value, [section]: fresh[section] } : fresh
    readNotice.value = undefined
    showReceipt('game.profile.reset', 'info')
  }

  async function importFile(file: File) {
    try {
      // 完整解析后才整体替换；格式错误不能留下半份新配置。
      draft.value = parseProfile(await file.text(), defaults())
      readNotice.value = undefined
      showReceipt('game.profile.imported', 'info')
    } catch (cause) {
      notifyFailure('profile_import', cause, 'game.profile.importFailed')
    }
  }

  // 导出和复制共享当前草稿，包含未保存的路径与环境变量，不会打包媒体文件。
  const json = computed(() => JSON.stringify(draft.value, null, 2))
  async function copy() {
    try {
      // 只有剪贴板确认写入，才显示已复制。
      await navigator.clipboard.writeText(json.value)
      showReceipt('game.profile.copied')
    } catch (cause) {
      notifyFailure('profile_copy', cause, 'game.profile.copyFailed')
    }
  }

  function download() {
    const url = URL.createObjectURL(new Blob([json.value], { type: 'application/json' }))
    const link = document.createElement('a')
    link.href = url
    link.download = profileFilename(draft.value.info.configName)
    link.click()
    // 浏览器在点击后才接管下载，不能在点击前释放对象地址。
    setTimeout(() => URL.revokeObjectURL(url), 1000)
  }
  void load()
  return { draft, synchronized, readNotice, loading, saving, saveBlocked, loadFailed, load, save, reset, importFile, copy, download }
}
