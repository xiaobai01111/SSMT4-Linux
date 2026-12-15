import { BrowserSaveUnprotected, writeDraftStorage } from '@/features/storage/browser'
import { configPublicationNotice, configReadOnlyNotice, handledFailure } from '@/diagnostics/operations'
import { gameErrorKey } from '@/features/games/error'
import type { GameResource } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import {
  parseProfile, profileDefaults, profileFilename, profileFileText, profileKey, profileSnapshot,
  profileToml, readProfileSnapshot, readProfile, type GameProfile,
} from '@/features/games/profile'

type Snapshot = ReturnType<typeof profileSnapshot>
type Replacement = keyof GameProfile | 'all'

// 同一控件在等待期间又有输入且宿主也更新了它，不能把新输入静默当作覆盖确认。
function refreshControl(target: object, key: string, { before, value }: { before: unknown, value: unknown }) {
  const input = Reflect.get(target, key)
  if (typeof value === 'object' && value && !Array.isArray(value)) return refreshInputs(input, before as object, value)
  const submitted = JSON.stringify(before)
  const received = JSON.stringify(value)
  if (submitted === received || JSON.stringify(input) === received) return false
  if (JSON.stringify(input) !== submitted) return true
  Reflect.set(target, key, value)
  return false
}

// 只回填请求期间没有继续编辑的控件。环境变量行一起更新，不能按下标覆盖新输入。
function refreshInputs(current: object, submitted: object, received: object): boolean {
  let overlapping = false
  for (const [key, value] of Object.entries(received)) {
    const before = Reflect.get(submitted, key)
    if (refreshControl(current, key, { before, value })) overlapping = true
  }
  return overlapping
}

export function useGameProfile(game: GameResource | undefined, showReceipt: (text: string, type?: 'info' | 'success') => void) {
  const defaults = () => profileDefaults(game?.id ?? '', game?.name ?? '')
  const key = profileKey(game?.id)
  const id = game?.id
  const bridge = import.meta.client && id ? window.ssmt4Desktop?.gameProfiles : undefined
  const t = useUiText()
  const draft = ref(defaults())
  // 已保存基线以文本固定，不随异步请求期间的编辑一同更新。
  const saved = ref<string | null>(null)
  const expected = shallowRef<Snapshot['expected']>(null)
  const replace = ref<Replacement[]>([])
  let submittedReplacements = 0
  const saveConflict = ref(false)
  const { publish } = useSavedGameInfo()
  const readNotice = ref<{ tone: 'error' | 'info', text: string }>()
  function notifyFailure(action: 'profile_save' | 'profile_import' | 'profile_copy' | 'profile_export', cause: unknown, notice: string) {
    showNotification('error', game?.name || t('game.settings.title'), t(handledFailure(action, cause, { notice, gameId: id })))
  }
  const loading = ref(false), saving = ref(false), loadFailed = ref(false)
  const serialized = computed(() => JSON.stringify(draft.value))
  // 比较规范化后的内容而不是对象引用：手动改回原值也应恢复「已同步」。
  const synchronized = computed(() => !saveConflict.value && !replace.value.length && serialized.value === saved.value)
  const cleanup = ref<{ key: string, text: string }>()
  const cleanupStatus = ref('')
  const cleanupReadFailure = ref('')
  const refreshing = ref(false)
  const bindingEntry = ref(false)
  let pendingEntry: string | undefined
  // 清理可能部分写入；未重新核实磁盘上的开关前不能再保存。
  const saveBlocked = computed(() => bindingEntry.value || refreshing.value || !!cleanupReadFailure.value
    || saveConflict.value || synchronized.value)

  // 更正入口由宿主随登记一起提交。切换页面也必须等回读结束，避免用旧草稿覆盖它。
  async function bindEntry(commit: () => Promise<unknown>) {
    bindingEntry.value = true
    try {
      await initialLoad
      const previous = draft.value.launch.executable
      try { await commit() }
      catch (cause) {
        // 恢复点未确认也可能已写入。保留原告警，同时防止下次保存恢复旧路径。
        if (configPublicationNotice(cause)) await refreshEntry(previous)
        throw cause
      }
      await refreshEntry(previous)
    } finally { bindingEntry.value = false }
  }

  async function refreshEntry(previous: string) {
    if (!id || !bridge || saved.value === null || (loadFailed.value && pendingEntry === undefined)) return
    try {
      const { profile } = await readProfileSnapshot(id, defaults())
      const executable = profile.launch.executable
      const baseline: GameProfile = JSON.parse(saved.value)
      // 回读也可能包含其他窗口刚保存的变更；这里只确认登记实际更新的字段。
      const raw = expected.value
      if (raw && baseline.launch.executable !== executable) {
        raw.launch = { ...raw.launch as object, executable }
      }
      baseline.launch.executable = executable
      saved.value = JSON.stringify(baseline)
      // 保留其他分组的未保存编辑，以及用户等待期间新输入的主程序。
      if (draft.value.launch.executable === previous) draft.value.launch.executable = executable
      if (pendingEntry !== undefined) {
        pendingEntry = undefined
        loadFailed.value = false
        readNotice.value = undefined
      }
    } catch (cause) {
      pendingEntry = previous
      loadFailed.value = true
      readNotice.value = { tone: 'error', text: handledFailure('profile_read', cause, { notice: 'game.profile.desktopReadFailed', gameId: id }) }
    }
  }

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
      // 清理失败时保留草稿和原始写入基线，不能把其他窗口的新值当成已确认的编辑。
      const { profile } = await readProfileSnapshot(id, defaults())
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
      return notifyFailure('profile_save', cause, configReadOnlyNotice(cause) ?? key ?? fallback)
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
    if (loading.value || saving.value) return
    // 更正已成功时只重试回读主程序，避免丢弃其他字段的本地编辑。
    if (pendingEntry !== undefined) return refreshEntry(pendingEntry)
    if (!bridge || !id) return readLocal()
    loading.value = true
    try {
      const snapshot = await readProfileSnapshot(id, defaults())
      loadFailed.value = false
      expected.value = snapshot.expected
      saved.value = JSON.stringify(snapshot.profile)
      // 仅初次打开可恢复旧版草稿。冲突后明确加载空档案时应回到默认值。
      if (snapshot.expected === null && !saveConflict.value) return readLocal(true)
      draft.value = snapshot.profile
      if (saveConflict.value && game) publish(game, snapshot.profile.info)
      saveConflict.value = false
      replace.value = []
      readNotice.value = undefined
    } catch (cause) {
      // 读取失败期间关闭编辑和保存，避免用默认值覆盖未读出的配置。
      loadFailed.value = !saveConflict.value
      readNotice.value = { tone: 'error', text: handledFailure('profile_read', cause, { notice: 'game.profile.desktopReadFailed', gameId: id }) }
    } finally { loading.value = false }
  }

  async function storeLocal(payload: string) {
    // 网页预览沿用原有本地格式，不把桌面并发校验信息导入存储。
    try {
      await writeDraftStorage(key, payload)
    } catch (cause) {
      if (!(cause instanceof BrowserSaveUnprotected)) throw cause
      // 源已提交时不要重试，也不能把未受保护误报为普通保存成功。
      return 'dataRecovery.browserSaveUnprotected'
    }
  }

  function refreshDraft(submitted: GameProfile, profile: GameProfile) {
    // 只确认发出请求前的替换操作，后续导入、重置的目标组即使仍是默认值也不能回填。
    replace.value.splice(0, submittedReplacements)
    for (const group of Object.keys(submitted) as (keyof GameProfile)[]) {
      const replaced = replace.value.includes('all') || replace.value.includes(group)
      const overlapping = replaced ? JSON.stringify(submitted[group]) !== JSON.stringify(profile[group])
        : refreshInputs(draft.value[group], submitted[group], profile[group])
      if (overlapping) saveConflict.value = true
    }
  }

  function acceptSaved(snapshot: Snapshot, submitted: GameProfile, warning?: string) {
    // 同步标志与下次请求的原始基线必须来自同一笔宿主回执。
    expected.value = snapshot.expected
    saved.value = JSON.stringify(snapshot.profile)
    refreshDraft(submitted, snapshot.profile)
    if (game) publish(game, snapshot.profile.info)
    readNotice.value = undefined
    if (warning) showNotification('warning', game?.name || t('game.settings.title'), t(warning))
    else if (!saveConflict.value) showReceipt('game.profile.saved')
  }

  async function refreshPublished(submitted: GameProfile, warning: string) {
    // 已发布告警不携带合并结果，只能回读实际配置，不可重试有清理副作用的提交。
    try {
      const snapshot = await readProfileSnapshot(id!, defaults())
      acceptSaved(snapshot, submitted, warning)
    } catch (cause) {
      showNotification('warning', game?.name || t('game.settings.title'), t(warning))
      saveConflict.value = true
      readNotice.value = { tone: 'error', text: handledFailure('profile_read', cause, { notice: 'game.profile.desktopReadFailed', gameId: id }) }
    }
  }

  async function storeDesktop(submitted: GameProfile) {
    // 重置可能重复操作；整份导入或重置包含所有分组，发出请求时合并范围。
    const scopes = replace.value.includes('all') ? ['all'] : [...new Set(replace.value)]
    const request = { expected: expected.value, draft: submitted, replace: scopes }
    const reply = await bridge!.save(id!, JSON.stringify(request))
    if (reply && 'error' in reply) {
      const notice = configPublicationNotice(reply)
      if (!notice) return handleSaveFailure(reply, reply.error)
      return refreshPublished(submitted, handledFailure('profile_save', reply, { notice, gameId: id }))
    }
    if (typeof reply?.value?.conflict !== 'boolean') throw new Error('未收到游戏配置保存回执')
    const snapshot = profileSnapshot(reply.value.profile, defaults())
    if (!reply.value.conflict) return acceptSaved(snapshot, submitted)
    // 保持草稿可复制和导出，明确放弃草稿前不能用新的基线重提旧值。
    if (game) publish(game, snapshot.profile.info)
    saveConflict.value = true
    readNotice.value = undefined
  }

  async function save() {
    if (saving.value || loading.value || loadFailed.value || saveBlocked.value) return
    cleanup.value = undefined
    cleanupStatus.value = ''
    // 冻结本次提交，保存回执不能提前发布仍在编辑的新输入。
    const payload = serialized.value
    submittedReplacements = replace.value.length
    saving.value = true
    try {
      const submitted: GameProfile = JSON.parse(payload)
      if (bridge && id) return await storeDesktop(submitted)
      acceptSaved({ expected: null, profile: submitted }, submitted, await storeLocal(payload))
    } catch (cause) {
      await handleSaveFailure(cause, bridge ? 'game.profile.desktopSaveFailed' : 'game.profile.localSaveFailed')
    } finally { saving.value = false }
  }

  function reset(section?: keyof GameProfile) {
    const fresh = defaults()
    // 只替换指定分组，保持其他组的未保存编辑。重置不更新已保存快照。
    draft.value = section ? { ...draft.value, [section]: fresh[section] } : fresh
    replace.value.push(section ?? 'all')
    readNotice.value = undefined
    showReceipt('game.profile.reset', 'info')
  }

  async function importFile(file: File) {
    try {
      // 完整解析后才整体替换；格式错误不能留下半份新配置。
      // 桌面端交由宿主按本游戏的模板校验，导入成功也要等用户保存才写入档案。
      const source = await profileFileText(file)
      if (bridge && id) {
        const reply = await bridge.importDraft(id, source)
        if (!reply || 'error' in reply || !reply.value) throw reply
        draft.value = reply.value
      } else draft.value = parseProfile(source, defaults())
      replace.value.push('all')
      readNotice.value = undefined
      showReceipt('game.profile.imported', 'info')
    } catch (cause) {
      notifyFailure('profile_import', cause, 'game.profile.importFailed')
    }
  }

  // 导出和复制共享当前草稿，包含未保存的路径与环境变量，不会打包媒体文件。
  // 在执行操作时生成 TOML。超出导入上限的内容不能作为可用的备份交付。
  function renderDraft() {
    // 每次操作重新生成，避免序列化失败后的重试误用上一次成功导出的内容。
    try {
      return profileToml(draft.value)
    } catch (cause) {
      notifyFailure('profile_export', cause, 'game.profile.exportFailed')
      return undefined
    }
  }

  async function copy() {
    // 配置过大时不触发系统剪贴板，也不能把导出失败误报为权限问题。
    const text = renderDraft()
    if (text === undefined) return
    try {
      // 只有剪贴板确认写入，才显示已复制。
      await navigator.clipboard.writeText(text)
      showReceipt('game.profile.copied')
    } catch (cause) {
      notifyFailure('profile_copy', cause, 'game.profile.copyFailed')
    }
  }

  function download() {
    const text = renderDraft()
    if (text === undefined) return
    try {
      const url = URL.createObjectURL(new Blob([text], { type: 'application/toml' }))
      // 浏览器在点击后才接管下载，不能在点击前释放对象地址。
      setTimeout(() => URL.revokeObjectURL(url), 1000)
      const link = document.createElement('a')
      link.href = url
      link.download = profileFilename(draft.value.info.configName)
      link.click()
    } catch (cause) {
      notifyFailure('profile_export', cause, 'game.profile.exportFailed')
    }
  }
  const initialLoad = load()
  return { draft, synchronized, readNotice, loading, saving, saveBlocked, saveConflict, loadFailed, load, save, reset, importFile, copy, download, bindEntry }
}
