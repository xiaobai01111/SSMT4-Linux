import { handledFailure } from '@/diagnostics/operations'
import type { IpcFailure } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import type { LogStorageForm, LogStoragePolicy } from '@/shared/diagnostics/logStorage'

declare global {
  interface Window {
    readonly ssmt4Diagnostics?: {
      openViewer(): Promise<IpcFailure | null | undefined>
      // 返回已保存的存储策略，而不是本次启动仍在使用的策略。
      storagePolicy(): Promise<LogStoragePolicy | IpcFailure | null>
      // 旧版预加载可能忽略读取选项，仍返回没有附加范围的快照。
      storagePolicy(view: 'form'): Promise<LogStorageForm | LogStoragePolicy | IpcFailure | null>
      setStoragePolicy(policy: LogStoragePolicy): Promise<LogStoragePolicy | IpcFailure | null>
    }
  }
}

// 两个入口共用桌面的全局日志窗口。
export function useLogViewer() {
  const bridge = import.meta.client ? window.ssmt4Diagnostics : undefined
  const openingViewer = ref(false)
  const t = useUiText()

  async function openViewer() {
    // 这里只禁用正在等待回执的按钮；是否复用已打开的窗口由主进程决定。
    if (!bridge || openingViewer.value) return
    openingViewer.value = true
    const notice = 'settings.logs.viewerOpenFailed'
    try {
      const reply = await bridge.openViewer()
      // 预加载以 undefined 表示成功；null 是宿主拒绝请求，不另外生成诊断。
      if (reply === null) showNotification('error', t('settings.logs.openViewer'), t(notice))
      else if (reply) throw reply
    } catch (cause) { showNotification('error', t('settings.logs.openViewer'), t(handledFailure('logs_open', cause, notice))) }
    finally { openingViewer.value = false }
  }

  return { bridge, openViewer, openingViewer }
}
