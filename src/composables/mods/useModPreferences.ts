import { BrowserSaveUnprotected } from '@/features/storage/browser'
import { showNotification } from '@/features/feedback/notifications'
import { modPreferenceDefaults, readModPreferences, writeModPreferences, type ModPreferences } from '@/features/mods/model'

export function useModPreferences() {
  const t = useUiText()
  const modPreferences = ref<ModPreferences>(modPreferenceDefaults())
  // 初次实际读取放在挂载后，服务端渲染没有 Chromium 存储上下文。
  onMounted(() => { modPreferences.value = readModPreferences() })

  let preferenceWrite = Promise.resolve()
  function save(next: () => ModPreferences, reset = false) {
    // 前一笔入队时可能尚未提交；轮到本笔才合并，避免连续修改覆盖彼此。
    preferenceWrite = preferenceWrite.then(async () => {
      try {
        modPreferences.value = await writeModPreferences(next())
        if (reset) showNotification('success', t('mods.settings.title'), t('mods.settings.resetDone'))
      } catch (cause) {
        // 写盘后丢失元数据回执时仍展示已保存值，不重新执行保存。
        if (cause instanceof BrowserSaveUnprotected) {
          modPreferences.value = cause.value as ModPreferences
          showNotification('warning', t('mods.settings.title'), t('dataRecovery.browserSaveUnprotected'))
        } else {
          showNotification('error', t('mods.settings.title'), t('settings.preferences.saveFailed'))
        }
      }
    })
  }

  function updateModPreferences(patch: Partial<ModPreferences>) {
    save(() => ({ ...modPreferences.value, ...patch }))
  }

  // 恢复默认值仍然是一笔显式保存，只在收到落盘结果后更新已保存偏好。
  function resetModPreferences() {
    save(modPreferenceDefaults, true)
  }

  return { modPreferences, updateModPreferences, resetModPreferences }
}
