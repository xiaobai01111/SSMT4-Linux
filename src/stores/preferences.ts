import { configPublicationNotice, configReadOnlyNotice, handledFailure, storageVolumeNotice } from '@/diagnostics/operations'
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
  const unconfirmed = ref(false)
  // 读取也排进同一个队列，避免观察到仍在提交的中间状态。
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
      let warning = false
      try {
        const reply = await accessPreferences(change)
        if (reply === null) error = notice
        else {
          confirmed.value = reply
          unconfirmed.value = false
        }
      } catch (cause) {
        const published = change && configPublicationNotice(cause)
        if (published) {
          const actual = await accessPreferences().catch(() => null)
          if (actual) confirmed.value = actual
          unconfirmed.value = !actual
          warning = true
        }
        // 普通失败回退这项选择；已发布但未能复读时仅保留上次观察到的值。
        const refused = change && configReadOnlyNotice(cause)
        error = handledFailure(change ? 'preferences_save' : 'preferences_read', cause, published || refused || storageVolumeNotice(cause) || notice)
      } finally {
        pending.shift()
      }
      // 失败提示使用当前界面语言，而不是请求排队前的语言。
      if (change && error) {
        const { language } = values.value
        showNotification(warning ? 'warning' : 'error', uiText(language, 'settings.preferences.title'), uiText(language, error))
      } else readError.value = unconfirmed.value ? '' : error
    })
    return queue
  }

  return { values, appearance, drafts, busy, readError, unconfirmed, update }
})
