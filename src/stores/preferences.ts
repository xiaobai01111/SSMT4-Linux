import { handledFailure } from '@/diagnostics/operations'
import { defineStore } from 'pinia'
import { computed, ref, shallowReactive, shallowRef } from 'vue'
import { accessPreferences, applyChange, defaults, type Change, type Preferences, type RangeKey } from '@/desktop/preferences'
import { showNotification } from '@/features/feedback/notifications'
import { uiText } from '@/shared/ui-text'

export type { Language, Theme } from '@/desktop/preferences'

export const usePreferencesStore = defineStore('ui-preferences', () => {
  const confirmed = shallowRef(defaults)
  const pending = shallowReactive<(Change | undefined)[]>([])
  const drafts = ref<Partial<Record<RangeKey, number>>>({})
  const readError = ref('')
  let queue = Promise.resolve()

  // 界面先展示排队的选择。较早的回执不能让新滑块值或开关状态闪回。
  const values = computed(() => pending.reduce<Preferences>(applyChange, confirmed.value))
  // 拖动中的数值只参与当前画面渲染，松开滑块才交给配置助手。
  const appearance = computed(() => ({ ...values.value.appearance, ...drafts.value }))
  const busy = computed(() => pending.length > 0)

  function update(change?: Change) {
    if (change?.[0] === 'appearance') drafts.value = {}
    // 清空表单和随后提交的修改保持点击顺序，磁盘操作均在前一回执之后开始。
    pending.push(change)
    queue = queue.then(async () => {
      const notice = change ? 'settings.preferences.saveFailed' : 'settings.preferences.readFailed'
      let error = ''
      try {
        const reply = await accessPreferences(change)
        if (reply === null) error = notice
        else confirmed.value = reply
      } catch (cause) {
        // 仅回退失败的这项，后续操作仍在最新确认的配置上继续。
        error = handledFailure(change ? 'preferences_save' : 'preferences_read', cause, notice)
      } finally {
        pending.shift()
      }
      if (change && error) {
        const { language } = values.value
        showNotification('error', uiText(language, 'settings.preferences.title'), uiText(language, error))
      } else readError.value = error
    })
    return queue
  }

  return { values, appearance, drafts, busy, readError, update }
})
