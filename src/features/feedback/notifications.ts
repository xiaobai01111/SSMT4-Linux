import { h, ref } from 'vue'
import { ElMessage } from 'element-plus/es/components/message/index'
import { ElNotification } from 'element-plus/es/components/notification/index'
import FeedbackProgress from '@/components/common/FeedbackProgress.vue'
import { hasMessage, messagesFor, translate } from '../../shared/translate.ts'
import { diagnosticReference } from '../../diagnostics/operations.ts'
import { createLogger } from '../../diagnostics/logging.ts'
import 'element-plus/es/components/message/style/css'
import 'element-plus/es/components/notification/style/css'
import '../../shared/notification.ts'
import '../../shared/notification.css'
import 'daisyui/components/button.css'

export type FeedbackType = 'primary' | 'success' | 'info' | 'warning' | 'error'
// 句柄只操作本次反馈，不让业务方关闭其他模块的提示。
export type FeedbackHandle = { close(): void }

export type NotificationOptions = {
  action?: { label: string, run: () => unknown, disabled?: () => boolean }
  persistent?: boolean
  // 即使带有操作按钮或节点 ID，也允许用户手动关闭并走自动倒计时，不强制重挂。
  dismissible?: boolean
  onDismiss?: () => void
  id?: string
  // 带插值的通知可指定日志文案键；false 表示宿主已在终态记录同一故障。
  logKey?: string | false
  // 后台通知不随当前恰好打开的原生弹窗一起关闭。
  windowScope?: boolean
}

// 常规通知只需要纯文本；重试和表单关联才附带行为。
export type NotificationMessage = NotificationOptions & { text: string }
type NotificationBody = string | NotificationMessage
export type NotificationView = { h: typeof h, ref: typeof ref }
export type NotificationRequest = { type: FeedbackType; title: string; body: NotificationBody }

declare global {
  var ssmt4Notify: {
    cardOptions(): { customClass: string, position: 'top-right', offset: number, duration: number, progress: boolean }
    show(notify: typeof ElNotification, vue: NotificationView, notice: NotificationRequest): () => void
  }
}

type DialogMessageTarget = { dialog: HTMLDialogElement; onClose: () => void }

const feedbackSummary = { success: '界面操作成功', warning: '界面操作警告', error: '界面操作失败' }
type LoggedFeedback = keyof typeof feedbackSummary
let keysByText: Map<string, string> | undefined

// 两种语言都用同一份中文摘要；没有桌面日志桥时不建索引。
function catalogKeys() {
  const keys = new Map<string, string>()
  for (const locale of ['en', 'zh-CN']) {
    const messages = messagesFor(locale, '')
    for (const key in messages) keys.set(messages[key]!, key)
  }
  return keys
}

function safeSummary(key: string) {
  return translate('zh-CN', key).replace(/\{[a-zA-Z]\w*\}/g, '…')
}

function feedbackEntry(type: LoggedFeedback, { text, logKey }: { text: string; logKey?: string }, title: string) {
  const keys = keysByText ??= catalogKeys()
  // 组合通知只匹配固定结果，后面的路径、任务详情和用户数据不进入日志。
  const key = logKey && hasMessage(logKey) ? logKey : keys.get(text) ?? keys.get(text.split(/ · |\r?\n/, 1)[0]!)
  if (key) return { event: key, message: safeSummary(key) }
  const titleKey = keys.get(title)
  const summary = feedbackSummary[type]
  if (titleKey) return { event: titleKey, message: `${safeSummary(titleKey)}：${summary}` }
  return { event: 'feedback_' + type, message: summary }
}

function logFeedback(type: FeedbackType, body: NotificationBody, title = '') {
  // 普通 info/primary 同时承载等待或说明，不能当成成功；浏览器预览不需要后备提示。
  if (type === 'info' || type === 'primary' || typeof window === 'undefined' || !window.ssmt4Logging) return
  const { text, logKey } = typeof body === 'string' ? { text: body } : body
  if (logKey === false || diagnosticReference(text) || diagnosticReference(title)) return
  const log = createLogger(window.ssmt4Logging)
  void log[type === 'success' ? 'info' : type]({ module: 'ui', ...feedbackEntry(type, { text, logKey }, title) })
}

// 普通消息沿用标题栏偏移；原生弹窗内使用独立位置，避免按同文案跨层合并。
export function showMessage(type: FeedbackType, text: string, target?: DialogMessageTarget): FeedbackHandle {
  logFeedback(type, text)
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
  logFeedback(type, body, title)
  return { close: ssmt4Notify.show(ElNotification, { h, ref }, { type, title, body }) }
}

// 在插槽渲染时读取响应式快照，而不是在创建通知时复制一份进度。
export function showProgressNotification(title: string, read: () => ProgressContent, onClose: () => void): FeedbackHandle {
  return ElNotification({
    ...ssmt4Notify.cardOptions(), title, type: 'info', onClose,
    message: () => h(FeedbackProgress, { ...read(), onResize: updateCardOffsets }),
  })
}
