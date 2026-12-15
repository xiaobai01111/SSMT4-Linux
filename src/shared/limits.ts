import { config } from './toml.ts'

// 宿主和表单共享整数范围，组件只在展示时换算单位。
export type NumericRange = { min: number, max: number, default: number }
type DownloadField = 'activeTasks' | 'connections' | 'perFile' | 'networkTimeoutSeconds'

interface DownloadRules {
  ranges: Record<DownloadField, NumericRange>
  // 带宽允许完整 u64 范围，读取后保持原始十进制文本。
  globalBytesPerSecond: { max: string, default: string }
}

export default config<DownloadRules>('src/shared/limits.toml')
