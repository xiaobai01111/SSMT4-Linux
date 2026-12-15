import type { ProtonReply } from './bridge'

export type MetadataAction = 'restore' | 'accept' | 'keep'
// 选择只回传报告和项目标识，不传原始内容、目标路径或候选代次。
export interface MetadataSelection { reportId: string, items: { id: string, action: MetadataAction }[] }
export interface MetadataRebuildSelection { reportId: string, items: string[] }
interface MetadataRebuildItem {
  // 不可选项目与自动处理的数据库结构没有确认 ID。
  id?: string
  reason?: string
}
interface MetadataRebuildResult {
  number: number
  kind: string
  outcome: 'verified' | 'verifiedPublicOnly' | 'notSelected' | 'unavailable' | 'needsConfiguration' | 'notVerified'
}
export interface MetadataItem {
  id: string
  kind: string
  key: string
  state: string
  fields: string[]
  // 上一代候选仍绑定当前头的代次，展示时才减一。
  generation: number
  actions: MetadataAction[]
  reason?: string | null
  // 复查目标只来自本轮宿主报告。缺省表示该入口不可用。
  browserSource?: string
  browserOffline?: true
  unobservedBrowser?: true
  verifyGame?: { game: string, job: string }
  repairableGameEvidence?: true
  source?: 'trusted' | 'backup' | 'previous' | 'fullBackup'
  needsConfiguration?: string[]
  receiptGroup?: string
  receiptState?: 'awaitingCheck' | 'conflict' | 'unavailable'
}
export interface MetadataStatus {
  reportId: string
  directory: string
  startedAt: number | null
  // 启停检查时间由宿主使用 Unix 秒；未完成或未能核对的历史状态独立表示。
  closedAt: number | null
  interrupted: boolean | null
  clean?: boolean | null
  mode: 'normal' | 'recovery'
  consistency?: 'healthy' | 'attention' | 'waiting' | 'pendingPlan' | 'partialPrivate' | 'empty'
  pending: boolean
  // 仅由宿主授权后台复查。窗口启动提示单独展示，不是可提交的恢复项目。
  resourcePending?: boolean
  startupNotices?: MetadataItem[]
  planProgress?: {
    scope: 'items' | 'database' | 'browser'
    phase: 'queued' | 'publishing' | 'settling' | 'settled'
    // 上次应用待办遇到的阻碍，不表示待办是否已经开始写入。
    blocker?: string
    // 仅记录该待办上次逐项回读，不代表当前数据状态。
    items: { kind: string, key: string, verified: boolean, privateFieldsUnverified?: true, source?: 'portable' }[]
    settledAt?: number
  } | null
  items: MetadataItem[]
  rebuild?: {
    items: (MetadataRebuildItem & {
      kind: string
      key: string
      status: 'trusted' | 'original' | 'unavailable' | 'archive'
      needsConfiguration: string[]
      // 用稳定的游戏键分组，不依赖缺失数据库中登记的名称。
      game?: string
      // 外部目录登记需要一并确认同任务的安装候选。
      requires?: string
      // 仅表示原配置引用这些版本，不证明组件已核验或安装。
      runtimeRefs?: string[]
    })[]
    blocker: string | null
    // 仅宿主证明结构可单独重建且无可选业务项目时，允许确认空集。
    schemaOnly: boolean
  }
  // 发布成功由宿主用 Unix 毫秒回执确认，保存待办不会生成回执。
  rebuiltAt?: number | null
  databaseRebuildReceipt?: MetadataRebuildResult[]
  browserProfileRebuild?: {
    items: (MetadataRebuildItem & {
      // 无法核验的来源不提供占位网址或确认 ID。
      origin: string | null
      kind: 'browser-bookmarks' | 'browser-mod-preferences' | 'browser-draft' | 'browser'
    })[]
    blocker: string | null
  }
  // 浏览器档案发布与业务库发布分开确认。
  browserProfileRebuiltAt?: number | null
  browserProfileRebuildReceipt?: MetadataRebuildResult[]
}
export interface MetadataHistoryRow {
  kind: string
  key: string
  jobId?: string
  // 原生任务号和游标可能超过 JS 安全整数；历史只读，不能拿来重启任务。
  status: string
  hidden: boolean
  updatedMs?: number
  subjectKind?: string
  runId?: string
  cursor?: string
  action?: string
  revision?: string
  stageCount?: number
  retryOf?: string
  subjectId?: string
}
export interface MetadataHistoryPage { rows: MetadataHistoryRow[], nextCursor: string | null }
export interface DiagnosticReportPreview { id: string, text: string, receipt: 'saved' | 'missingStore' | 'noReceipt' | 'unavailable' }
export type MetadataSafeRepairResult =
  | { outcome: 'repaired' | 'noChange', reportRebuilt: boolean, headResults: number, unverifiedHeadResults: number, report: MetadataStatus }
  | { outcome: 'unavailable', report: MetadataStatus }
  | { outcome: 'pending' | 'protected' }
export type MetadataBrowserOfflineResult =
  | { outcome: 'checked' | 'partial', report: MetadataStatus }
  | { outcome: 'busy' | 'unavailable' }

export type PortableSettingsReply =
  | { status: 'cancelled' | 'failed' | 'stale' | 'queued' }
  | { status: 'saved' | 'publishedUnsynced', filename: string, recoveryCode: string }
  | { status: 'selected', id: string }
  | { status: 'preview', id: string, sourceId: string, homeGameIds: string[], homeGameSelected: string,
    currentHomeGameIds: string[] | null, currentHomeGameSelected: string | null, canApply: boolean }

export interface MetadataBridge {
  status: () => Promise<ProtonReply<MetadataStatus>>
  check: (id?: string) => Promise<ProtonReply<MetadataStatus>>
  checkBrowserOffline: () => Promise<ProtonReply<MetadataBrowserOfflineResult>>
  checkBrowserSource?: (digest: string, reportId: string) => Promise<ProtonReply<MetadataBrowserOfflineResult>>
  cancelCheck: (id: string) => Promise<ProtonReply<{ requested: boolean }>>
  safeRepair: () => Promise<ProtonReply<MetadataSafeRepairResult>>
  repairGameEvidence: (key: string, reportId: string) => Promise<ProtonReply<MetadataStatus>>
  plan: (selection: MetadataSelection) => Promise<ProtonReply<MetadataStatus>>
  rebuild: (selection: MetadataRebuildSelection) => Promise<ProtonReply<MetadataStatus>>
  rebuildBrowserProfile: (selection: MetadataRebuildSelection) => Promise<ProtonReply<MetadataStatus>>
  cancel: () => Promise<ProtonReply<MetadataStatus>>
  history: (cursor?: string) => Promise<ProtonReply<MetadataHistoryPage>>
  restart: () => Promise<ProtonReply<MetadataStatus>>
  previewDiagnosticReport: () => Promise<ProtonReply<DiagnosticReportPreview>>
  saveDiagnosticReport: (id: string) => Promise<ProtonReply<{ status: 'saved' | 'cancelled' | 'publishedUnsynced', filename?: string }>>
  exportPortableSettings: () => Promise<ProtonReply<PortableSettingsReply>>
  choosePortableSettings: () => Promise<ProtonReply<PortableSettingsReply>>
  verifyPortableSettings: (id: string, recoveryCode: string) => Promise<ProtonReply<PortableSettingsReply>>
  applyPortableSettings: (id: string) => Promise<ProtonReply<PortableSettingsReply>>
  discardPortableSettings: (id: string) => Promise<null>
}
