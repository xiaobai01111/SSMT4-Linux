import type { ElNotification } from 'element-plus/es/components/notification/index'
import type { NotificationMessage, NotificationRequest, NotificationView } from '../features/feedback/notifications'

// 两个渲染器使用同一个通知呈现；独立日志窗口从本地发行文件取得 Vue 和 Element Plus。
(() => {
  function cardOptions(): ReturnType<typeof ssmt4Notify.cardOptions> {
    const offset = document.querySelector('.titlebar')?.getBoundingClientRect().bottom ?? 0
    return { customClass: 'app-feedback', position: 'top-right', offset, duration: 4500, progress: true }
  }

  function content({ h, ref }: NotificationView, { text, action, id }: NotificationMessage) {
    // 重挂载沿用这份忙碌状态，不能在原操作未完成时再次提交。
    const busy = ref(false)
    async function run() {
      if (!action || busy.value || action.disabled?.()) return
      busy.value = true
      try { await action.run() } finally { busy.value = false }
    }
    return () => h('div', [h('p', { id }, text), action && h('button', {
      type: 'button', class: 'btn btn-sm', disabled: busy.value || Boolean(action.disabled?.()), onClick: run,
    }, action.label)])
  }

  function show(notify: typeof ElNotification, vue: NotificationView, { type, title, body }: NotificationRequest) {
    const message = typeof body === 'string' ? { text: body } : body
    const { text, action, id, persistent, windowScope, dismissible, onDismiss } = message
    const customBody = Boolean(action || id)
    // 有业务操作或供表单引用的 ID 时，默认仅业务方可以永久关闭；显式允许关闭的通知走正常倒计时与关闭按钮。
    const required = customBody && !dismissible
    const props = { ...cardOptions(), type, title,
      message: customBody ? content(vue, message) : text,
      ...(required || persistent ? { duration: 0, progress: false } : {}),
      showClose: !required,
    }
    let modal = windowScope ? null : document.activeElement?.closest<HTMLDialogElement>('dialog:modal')
      ?? document.querySelector<HTMLDialogElement>('dialog:modal')
    let dismiss: () => void
    let closed = false
    function dispose() {
      if (closed) return
      closed = true
      modal?.removeEventListener('close', dialogClosed)
      dismiss()
    }
    function dialogClosed() {
      if (!required) return dispose()
      // 通知可能属于底下的页面；对话框关闭后，仍有效的重试返回主窗口。
      modal = null
      dismiss()
    }
    function remount() {
      if (closed) return
      // Escape 触发通知退出后，对话框可能也已经离开顶层。
      if (modal && !modal.open) {
        modal.removeEventListener('close', dialogClosed)
        modal = null
      }
      mount()
    }
    function mount() {
      const { close: hide } = notify({ ...props, ...(modal && { appendTo: modal, position: 'top-left', offset: 0 }),
        onClose: vnode => {
          // 退场动画尚未移除旧节点；表单引用的 ID 不能同时出现在两个卡片里。
          if (id) vnode.el?.querySelector('p[id]')?.removeAttribute('id')
          // Element Plus 会响应全局 Escape；等它更新堆叠偏移后再恢复操作入口。
          if (required && !closed) return setTimeout(remount, 0)
          modal?.removeEventListener('close', dialogClosed)
          // 非业务主动 dispose（用户点击关闭、按 Escape 或倒计时结束）时记录已阅。
          if (!closed) {
            closed = true
            onDismiss?.()
          }
        },
      })
      dismiss = hide
    }
    mount()
    // 顶层弹窗里的通知不能被页面堆叠盖住，也不能在关闭弹窗后滞留。
    modal?.addEventListener('close', dialogClosed, { once: true })
    return dispose
  }

  globalThis.ssmt4Notify = { cardOptions, show }
})()
