import { BrowserSaveUnprotected, browserStorageBridge, desktopModPreferences } from '@/features/storage/browser'
import { showNotification } from '@/features/feedback/notifications'
import { modPreferenceDefaults, type ModPreferences } from '@/features/mods/model'
import { readPreviewPreferences, savePreviewPreferences } from '@/features/mods/preview'

export function useModPreferences() {
  const t = useUiText()
  // 临时恢复窗口没有可写的浏览器档案。
  const preferencesReadOnly = Boolean(import.meta.client && window.ssmt4Desktop?.recovery)
  // 占位值只用于渲染。没有可信读数时不接受编辑，不从界面值推断导入行为。
  const placeholder = { ...modPreferenceDefaults(), autoEnableOnImport: false }
  const snapshot = shallowRef<ModPreferences>()
  const failure = ref('')
  const pending = ref(0)
  // 缺少可信基线时，禁用“恢复默认”。
  const canEdit = computed(() => !!snapshot.value && !failure.value)
  const modPreferences = computed(() => ({
    ...(snapshot.value ?? placeholder),
    canEdit: canEdit.value,
    canImportFolder: canEdit.value && pending.value === 0,
  }))

  async function load() {
    if (preferencesReadOnly) return
    snapshot.value = undefined
    failure.value = ''
    try {
      snapshot.value = browserStorageBridge('data') ? await desktopModPreferences() : readPreviewPreferences()
      if (!snapshot.value) throw new Error('BROWSER_STORAGE_READ_UNAVAILABLE')
    } catch {
      failure.value = 'settings.preferences.readFailed'
    }
  }
  onMounted(load)
  // 重试只重新读取，绝不重放一笔结果未知的写入。
  useFeedbackNotice(() => failure.value ? {
    type: 'error', title: t('mods.settings.title'), text: t(failure.value), persistent: true,
    action: { label: t('game.common.retry'), run: load },
  } : undefined)

  // 只允许重置修改多项。普通编辑来自单个控件，后端会再次核验字段和原值。
  let preferenceWrite = Promise.resolve(true)
  function save(patch?: Partial<ModPreferences>) {
    if (!canEdit.value || (patch && Object.keys(patch).length !== 1)) return Promise.resolve(false)
    pending.value++
    preferenceWrite = preferenceWrite.then(async () => {
      try {
        // 连续操作逐笔使用上一次确认的快照。若前一笔失败，先重新读取再接受新编辑。
        const expected = snapshot.value
        if (!expected || failure.value) return false
        const saved = browserStorageBridge('data')
          ? await desktopModPreferences(patch ? { expected, patch } : { expected, reset: true })
          : savePreviewPreferences(expected, patch)
        if (!saved) throw new Error('BROWSER_STORAGE_WRITE_UNAVAILABLE')
        snapshot.value = saved
        if (!patch) showNotification('success', t('mods.settings.title'), t('mods.settings.resetDone'))
      } catch (cause) {
        // 写盘成功而元数据回执丢失时，使用实际已保存的值，不重试这笔写入。
        if (cause instanceof BrowserSaveUnprotected) {
          snapshot.value = cause.value as ModPreferences
          showNotification('warning', t('mods.settings.title'), t('dataRecovery.browserSaveUnprotected'))
        } else {
          failure.value = 'settings.preferences.saveFailed'
          return false
        }
      } finally { pending.value-- }
      return true
    })
    return preferenceWrite
  }

  return {
    modPreferences,
    preferencesReadOnly,
    updateModPreferences: (patch: Partial<ModPreferences>) => save(patch),
    resetModPreferences: () => save(),
  }
}
