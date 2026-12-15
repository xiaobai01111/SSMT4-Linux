import schema from '../../shared/limits.ts'
import { validProxyAddress } from '../../shared/proxy.ts'
import type { DownloadLimits } from '../../desktop/bridge'

export interface DownloadDraft {
  activeTasks: string
  connections: string
  perFile: string
  rate: string
  networkTimeoutSeconds: string
  proxyMode: 'system' | 'direct' | 'custom'
  proxyAddress: string
}

type ParsedDraft = { limits: DownloadLimits; field?: never; error?: never }
  | { field: Exclude<keyof DownloadDraft, 'proxyMode'>; error: string; limits?: never }

// 1 MiB 是 2^20 字节。用 21 位十进制定点数，半个字节的舍入边界也能精确表示。
const precision = 21
const scale = 10n ** BigInt(precision)
const bytesPerMiB = 1_048_576n
const unitsPerByte = scale / bytesPerMiB
const maxRateBytes = BigInt(schema.globalBytesPerSecond.max)
const maxScaled = maxRateBytes * unitsPerByte
const maxWholeDigits = (maxRateBytes / bytesPerMiB).toString().length
const overflow = 'download.config.validation.rateOverflow'

function formatRate(bytes: string): string {
  // 左侧补零保留整数位；不经过 Number，以免重存配置时改变超大限速。
  const digits = (BigInt(bytes) * unitsPerByte).toString().padStart(precision + 1, '0')
  const whole = digits.slice(0, -precision)
  const fraction = digits.slice(-precision).replace(/0+$/, '')
  return fraction ? `${whole}.${fraction}` : whole
}

export const downloadLimitBounds = {
  ...schema.ranges,
  rate: { maxMiB: formatRate(schema.globalBytesPerSecond.max), maxBytes: schema.globalBytesPerSecond.max },
}

export function downloadDraft(limits: DownloadLimits): DownloadDraft {
  // 环境模式只读写选择本身，不向渲染进程传递环境中的代理地址。
  const proxyMode = limits.proxy === 'system' || limits.proxy === 'direct' ? limits.proxy : 'custom'
  return { proxyMode, proxyAddress: proxyMode === 'custom' ? limits.proxy : '',
    activeTasks: String(limits.activeTasks), connections: String(limits.connections),
    perFile: String(limits.perFile), rate: formatRate(limits.globalBytesPerSecond),
    networkTimeoutSeconds: String(limits.networkTimeoutSeconds) }
}

function parseRate(text: string): bigint | string {
  const value = text.trim()
  if (!/^(?:\d+(?:\.\d*)?|\.\d+)$/.test(value)) return 'download.config.validation.rateFormat'
  const [integer = '', fraction = ''] = value.split('.')
  // 先比较整数位数，避免粘贴长串时构造巨大整数。
  const whole = integer.replace(/^0+/, '')
  if (whole.length > maxWholeDigits) return overflow
  const scaled = BigInt(whole || '0') * scale + BigInt(fraction.slice(0, precision).padEnd(precision, '0'))
  // 舍入阈值本身精确到前 21 位；其余位只可能影响是否严格超过上界。
  if (scaled > maxScaled || (scaled === maxScaled && /[1-9]/.test(fraction.slice(precision)))) return overflow
  const rounded = (scaled + unitsPerByte / 2n) / unitsPerByte
  // 非零限速不能意外保存成“不限速”。确实需要不限速时必须明确输入零。
  if (!rounded && /[1-9]/.test(value)) return 'download.config.validation.rateTooSmall'
  return rounded
}

function count(text: string, { min, max }: { min: number; max: number }): number | null {
  // 不接受科学记数法或截断小数；只有通过范围检查的小整数才能进入 IPC。
  if (!/^\d+$/.test(text)) return null
  const value = Number(text)
  return value >= min && value <= max ? value : null
}

// 切换回直连或环境模式时，隐藏的手填地址不参与校验或保存。
export function parseDownloadDraft(draft: DownloadDraft): ParsedDraft {
  const proxy = draft.proxyMode === 'custom' ? draft.proxyAddress.trim() : draft.proxyMode
  if (draft.proxyMode === 'custom' && !validProxyAddress(proxy)) return { field: 'proxyAddress', error: 'download.config.validation.proxy' }
  return parseLimits(draft, proxy)
}

function parseLimits(draft: DownloadDraft, proxy: string): ParsedDraft {
  const activeTasks = count(draft.activeTasks, downloadLimitBounds.activeTasks)
  const connections = count(draft.connections, downloadLimitBounds.connections)
  const perFile = count(draft.perFile, downloadLimitBounds.perFile)
  if (activeTasks === null) return { field: 'activeTasks', error: 'download.config.validation.activeTasks' }
  if (connections === null) return { field: 'connections', error: 'download.config.validation.connections' }
  if (perFile === null) return { field: 'perFile', error: 'download.config.validation.perFile' }
  // 表单仅做逐项输入提示和显示单位换算，跨字段的并发限制由下载服务统一检查。
  const rate = parseRate(draft.rate)
  if (typeof rate === 'string') return { field: 'rate', error: rate }
  // 与并发数采用相同的整数语法，避免小数或科学记数法通过表单进入配置。
  const networkTimeoutSeconds = count(draft.networkTimeoutSeconds, downloadLimitBounds.networkTimeoutSeconds)
  if (networkTimeoutSeconds === null) return { field: 'networkTimeoutSeconds', error: 'download.config.validation.networkTimeout' }
  return { limits: { activeTasks, connections, perFile, globalBytesPerSecond: rate.toString(), networkTimeoutSeconds, proxy } }
}
