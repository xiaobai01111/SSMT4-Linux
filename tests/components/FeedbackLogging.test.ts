import { expect, test, vi } from 'vitest'
import { translate } from '../../src/shared/translate.ts'
import { showMessage, showNotification } from '@/features/feedback/notifications'
import { mountSurface } from './support/mount'

test('双语反馈保留业务语义，但不重复编号故障或落盘用户数据', async () => {
  const write = vi.fn<NonNullable<Window['ssmt4Logging']>['write']>().mockResolvedValue(undefined)
  await mountSurface({ render: () => null }, { globals: { ssmt4Logging: { write } } })
  const title = translate('en', 'settings.logs.storage')
  const secret = 'https://example.test/?token=never-log'
  const failed = translate('en', 'settings.logs.saveFailed')
  // 不同语言的原生编号可能藏在组合通知中，也可能就在文案末尾。
  showNotification('error', title, `${failed} [Diagnostic aa2c81ec-c245-49cb-bd11-132a976c9704] · ${secret}`)
  showNotification('warning', title, `${secret} [诊断 1-18e-aa]`)
  showNotification('error', title, { logKey: false, text: `${failed} · ${secret}` })
  showMessage('info', translate('en', 'game.settings.saving'))
  expect(write).not.toHaveBeenCalled()

  // 不合法的编号不能掩盖真实失败；日志使用已知业务标题而非原始错误文本。
  showNotification('error', title, `${secret} [Diagnostic invalid-id]`)
  const logKey = 'download.job.networkPausedNotice'
  // 模板中的可变值不受信任，只核对固定业务说明，不能把插值落盘。
  showNotification('warning', secret, { logKey, text: translate('en', logKey, { reason: secret }) })
  showMessage('warning', translate('en', 'game.runtime.hostLibrariesWarning'))
  expect(write.mock.calls.map(([{ level, event, message }]) => ({ level, event, message }))).toEqual([
    { level: 'ERROR', event: 'settings.logs.storage', message: '日志存储：界面操作失败' },
    { level: 'WARNING', event: logKey, message: '下载已暂停：…' },
    { level: 'WARNING', event: 'game.runtime.hostLibrariesWarning', message: '关闭容器后，Proton 直接使用宿主库，部分版本或游戏可能无法启动。' },
  ])
  expect(JSON.stringify(write.mock.calls)).not.toContain(secret)
})
