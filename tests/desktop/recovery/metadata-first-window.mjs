import { liveProfile } from './metadata-live-profile.mjs'
import { proveNewerDatabase } from './metadata-degraded.mjs'
import { proveResourceBusy } from './metadata-resource-busy.mjs'
import { proveDiagnosticReport } from './metadata-diagnostic-report.mjs'
import { proveReceiptGroups } from './metadata-receipt-groups.mjs'
import { provePlanSettlement } from './metadata-plan-settlement.mjs'
import { provePreviousGameProfile } from './metadata-previous-game-profile.mjs'
import { provePreviousGeneration } from './metadata-previous-generation.mjs'
import { proveTruncatedConfig } from './metadata-truncated-config.mjs'
import { proveStartupSidecars } from './metadata-startup-sidecars.mjs'
import { proveConfigObservation } from './metadata-config-observation.mjs'
import { proveDatabaseRescue } from './metadata-database-rescue.mjs'
import { proveCheckCancel } from './metadata-check-cancel.mjs'

// 这些场景自行建立基线；注册后不会预先写入主题、收藏或 HTTP 历史来源。
export const firstWindowScenarios = new Map([
  ['--cancel-check', proveCheckCancel],
  // 设置包只在明确选择对应专项后加载，其依赖不会进入默认启动计时路径。
  ['--portable-settings', async (page, context) => (await import('./metadata-portable-settings.mjs')).provePortableSettings(page, context)],
  ['--portable-fallback', async (page, context) => (await import('./metadata-portable-settings.mjs')).provePortableFallback(page, context)],
  ['--safe-repair', async (page, context) => (await import('./metadata-safe-repair.mjs')).proveSafeRepair(page, context)],
  ['--sources-isolation', async (page, context) => (await import('./metadata-sources-isolation.mjs')).proveSourcesIsolation(page, context)],
  ['--browser-sources', async (page, context) => (await import('./metadata-browser-sources.mjs')).proveBrowserSources(page, context)],
  ['--browser-source-check', async (page, context) => (await import('./metadata-browser-source-check.mjs')).proveBrowserSourceCheck(page, context)],
  ['--truncated-config', proveTruncatedConfig],
  // 下列业务库检查须接管同一个首窗，在注入故障前完成各自的原生关闭握手。
  ['--newer-database', proveNewerDatabase],
  ['--startup-sidecars', proveStartupSidecars],
  ['--config-observation', proveConfigObservation],
  ['--dual-database-rescue', proveDatabaseRescue],
  ['--diagnostic-report', proveDiagnosticReport],
  ['--receipt-groups', proveReceiptGroups],
  ['--plan-settlement', provePlanSettlement],
  ['--previous-generation', provePreviousGeneration],
  ['--previous-game-profile', provePreviousGameProfile],
  ['--live-profile', liveProfile],
  // 资源检查使用同一监督重启与私有显示，但它接收整轮夹具而非独立页面参数。
  ['--resource-busy', (first, context) => proveResourceBusy({ ...context, first })],
])
