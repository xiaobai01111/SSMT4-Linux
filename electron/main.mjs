import { startApplication } from '../src/windows/application.ts'
import { bindLogViewer } from './ipc/diagnostics/live-log.mjs'
import { prepareMinidump } from './ipc/probes.mjs'
import { openDesktopLog } from './transport/log/resilient-log.mjs'
import { connectMainWindow, readRuntime } from './ipc/bindings.mjs'
import { accessPreferences } from './ipc/settings.mjs'
import { execDesktop, hasDesktopSupervisor, watchWindowShutdown } from './transport/launcher.mjs'
import { openMetadataSession } from './ipc/recovery/metadata.mjs'
import { downloadCenter } from './ipc/downloads/download-center.mjs'
import { gameMediaScheme } from './ipc/library/bindings.mjs'

// 只接入本轮由宿主交接的服务；窗口退出后由 Rust 监督器排空工作线程。
function connectDownloads(session) {
  const available = session.databaseReady && process.env.SSMT4_DOWNLOAD_SOCKET !== undefined
  return downloadCenter(available)
}

// 入口只交付已绑定的通信方法，具体建窗与关闭顺序由前端负责。
startApplication({
  hasDesktopSupervisor, execDesktop, watchWindowShutdown, openMetadataSession,
  openDesktopLog, bindLogViewer, connectDownloads, accessPreferences, prepareMinidump, gameMediaScheme, connectMainWindow, readRuntime,
})
