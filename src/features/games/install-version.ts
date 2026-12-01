import type { GameInstallStatus } from '@/desktop/bridge'

export function describeInstalledVersion(
  { status, readError, reading }: { status: GameInstallStatus | null, readError: string, reading: boolean },
  t: (key: string, params?: Record<string, string | number>) => string,
): string {
  // 刷新已有登记时继续显示上一次状态；首次读取才显示等待提示。
  if (reading && !status) return t('game.install.reading')
  if (readError || !status) return t('game.install.readFailed')

  // 资源或日志读取失败不会影响安装登记；登记查询失败不会返回状态对象。
  const installed = status.installed
  if (!installed) return t('game.install.notInstalled')
  const version = installed.version || t('game.install.unknownVersion')
  return installed.online ? version : t('game.install.registeredOfflineVersion', { version })
}
