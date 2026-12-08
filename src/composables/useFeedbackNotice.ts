import { nextTick, onScopeDispose, watch } from 'vue'
import { showNotification, type FeedbackType, type NotificationOptions } from '@/features/feedback/notifications'

export type FeedbackNotice = NotificationOptions & { type: FeedbackType, title: string, text: string }

// 监听展示内容而不是选项对象；后台重复快照及重试按钮状态不会重新打开通知。
export function useFeedbackNotice(read: () => FeedbackNotice | undefined) {
  let dismiss: (() => void) | undefined
  let revision = 0
  watch(() => {
    const notice = read()
    return notice && JSON.stringify([notice.type, notice.title, notice.text, notice.action?.label, notice.id, notice.persistent, notice.dismissible])
  }, async () => {
    const current = ++revision
    // 子组件先挂载，等待父级原生对话框进入顶层后再决定通知挂载点。
    await nextTick()
    if (current !== revision || typeof document === 'undefined') return
    dismiss?.()
    const notice = read()
    dismiss = notice && showNotification(notice.type, notice.title, notice).close
  }, { immediate: true, flush: 'post' })
  // 先废弃仍在等待挂载的请求，再关闭当前卡片。
  onScopeDispose(() => { revision++; dismiss?.() })
}
