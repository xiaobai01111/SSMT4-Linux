import type { App, CrashReporter, Dialog } from 'electron'
import type { Language } from '../desktop/preferences.ts'
import { join } from 'node:path'
import { translate } from '../shared/translate.ts'

const directory = 'diagnostic-minidumps'

// 崩溃转储只征求本次许可，取消或回车均保持未开启状态。
async function confirmMinidump(dialog: Dialog, language: Language = 'zh-CN') {
  const t = (key: string, params?: Record<string, string | number>) => translate(language, key, params)
  const { response } = await dialog.showMessageBox({
    type: 'warning', buttons: [t('desktop.minidump.decline'), t('desktop.minidump.allowOnce')], defaultId: 0, cancelId: 0,
    message: t('desktop.minidump.question'),
    detail: t('desktop.minidump.detail', { directory }),
  })
  return response === 1
}

// 本次允许转储时仅附加日志会话号，不传递用户设置或其他诊断内容。
interface DumpOptions {
  app: App
  crashReporter: CrashReporter
  dialog: Dialog
  sessionId?: string
  language?: Language
}

// Crashpad 不能在同一进程中停用，须在显示主窗口前同时确认开关、许可和本轮档案。
export async function configureMinidumps({ app, crashReporter, dialog, sessionId, language }: DumpOptions, prepare: () => Promise<string>) {
  if (process.env.SSMT4_LOCAL_MINIDUMPS !== '1' || !await confirmMinidump(dialog, language)) return false
  const path = await prepare()
  // 只接受当前档案下的固定目录，不能由回执改变 Crashpad 所用档案。
  if (path !== join(app.getPath('userData'), directory)) throw new Error('转储目录回执无效')
  app.setPath('crashDumps', path)
  crashReporter.start({ uploadToServer: false, globalExtra: sessionId ? { ssmt4_session: sessionId } : {} })
  return true
}
