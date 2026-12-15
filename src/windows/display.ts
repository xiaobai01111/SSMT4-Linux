import type { Screen } from 'electron'

// 只在真实启动时取主屏像素；虚拟显示缺少有效探测结果时由宿主自行选择。
export function primaryDisplaySize(screen?: Pick<Screen, 'getPrimaryDisplay'>) {
  const display = screen?.getPrimaryDisplay()
  if (!display?.detected) return
  const { size, scaleFactor } = display
  return `${Math.round(size.width * scaleFactor)}x${Math.round(size.height * scaleFactor)}`
}
