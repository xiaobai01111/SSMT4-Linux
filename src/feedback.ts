import { h, ref } from 'vue'
import { ElMessage, ElNotification } from 'element-plus'
import FeedbackProgress from '@/components/common/FeedbackProgress.vue'
import 'element-plus/es/components/message/style/css'
import 'element-plus/es/components/notification/style/css'
import '../electron/shared/notification.js'
import '../electron/shared/notification.css'
import 'daisyui/components/button.css'

export type FeedbackType = 'primary' | 'success' | 'info' | 'warning' | 'error'
// 句柄只操作本次反馈，不让业务方关闭其他模块的提示。
export type FeedbackHandle = { close(): void }

export type NotificationOptions = {
  action?: { label: string, run: () => unknown, disabled?: () => boolean }
  persistent?: boolean
  id?: string
  // 后台通知不随当前恰好打开的原生弹窗一起关闭。
  windowScope?: boolean
}

// 常规通知只需要纯文本；重试和表单关联才附带行为。
type NotificationBody = string | (NotificationOptions & { text: string })

declare global {
  var ssmt4Notify: {
    cardOptions(): { customClass: string, position: 'top-right', offset: number, duration: number, progress: boolean }
    show(notify: typeof ElNotification, vue: { h: typeof h, ref: typeof ref },
      notice: { type: FeedbackType; title: string; body: NotificationBody }): () => void
  }
}

type DialogMessageTarget = { dialog: HTMLDialogElement; onClose: () => void }

// 普通消息沿用标题栏偏移；原生弹窗内使用独立位置，避免按同文案跨层合并。
export function showMessage(type: FeedbackType, text: string, target?: DialogMessageTarget): FeedbackHandle {
  const titlebar = target ? null : document.querySelector('.titlebar')
  return ElMessage({
    type, message: text, customClass: 'app-feedback',
    appendTo: target?.dialog, placement: target ? 'bottom' : undefined, onClose: target?.onClose,
    offset: titlebar ? titlebar.getBoundingClientRect().bottom + 12 : 16,
    duration: 3000, showClose: true, grouping: true,
  })
}

export type ProgressContent = { label: string; detail?: string; percent?: number }

const position = 'top-right'

function updateCardOffsets() {
  ElNotification.updateOffsets(position)
}

// Vue 页面和独立日志查看器通过同一个呈现入口打开通知。
export function showNotification(type: FeedbackType, title: string, body: NotificationBody): FeedbackHandle {
  return { close: ssmt4Notify.show(ElNotification, { h, ref }, { type, title, body }) }
}

// 在插槽渲染时读取响应式快照，而不是在创建通知时复制一份进度。
export function showProgressNotification(title: string, read: () => ProgressContent, onClose: () => void): FeedbackHandle {
  return ElNotification({
    ...ssmt4Notify.cardOptions(), title, type: 'info', onClose,
    message: () => h(FeedbackProgress, { ...read(), onResize: updateCardOffsets }),
  })
}
