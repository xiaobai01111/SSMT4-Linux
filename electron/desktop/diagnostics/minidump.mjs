import { lstat, mkdir, statfs } from 'node:fs/promises'
import { join } from 'node:path'
import { translate } from '../../../locales/translate.mjs'

const directory = 'diagnostic-minidumps'

// Crashpad 不能在当前进程中停用。只允许用户启动时显式选择，不接受 renderer 的 IPC 开关。
export async function localMinidumps({ app, crashReporter, dialog, sessionId, language }) {
  if (process.env.SSMT4_LOCAL_MINIDUMPS !== '1') return false
  const t = (key, params) => translate(language, key, params)
  const { response } = await dialog.showMessageBox({
    type: 'warning', buttons: [t('desktop.minidump.decline'), t('desktop.minidump.allowOnce')], defaultId: 0, cancelId: 0,
    message: t('desktop.minidump.question'),
    detail: t('desktop.minidump.detail', { directory }),
  })
  if (response !== 1) return false
  const path = join(app.getPath('userData'), directory)
  await mkdir(path, { mode: 0o700 }).catch(error => { if (error.code !== 'EEXIST') throw error })
  // 不跟随既有链接，也不接收共享目录；Crashpad 内容仅供本地用户自行查看。
  const dir = await lstat(path)
  if (!dir.isDirectory() || dir.uid !== process.getuid() || (dir.mode & 0o077)) throw new Error('转储目录权限不安全')
  // 按普通用户可用块数计算下限，不把文件系统保留空间计入转储预算。
  const disk = await statfs(path, { bigint: true })
  if (disk.bavail * disk.bsize < 256n * 1024n * 1024n) throw new Error('转储可用空间不足')
  app.setPath('crashDumps', path)
  crashReporter.start({ uploadToServer: false, globalExtra: sessionId ? { ssmt4_session: sessionId } : {} })
  return true
}
