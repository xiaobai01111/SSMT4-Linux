import type { ResourceCheck } from '@/desktop/bridge'

export function resourceErrorKey(code: ResourceCheck['errorCode']) {
  switch (code) {
    case 'RESOURCE_CHECK_REQUIRED': return 'resource.checkRequired'
    case 'RESOURCE_SOURCE_CHANGED': return 'resource.actions.sourceChanged'
    case 'RESOURCE_OPERATION_FAILED': return 'resource.operationFailed'
  }
}

// null 时卸载提醒；空路径仍显示。目录就绪后再次丢失时重新挂载弹窗。
export function useMissingResourceDirectory() {
  const directory = useState<string | null>('missing-resource-directory', () => null)
  const failure = useState('missing-resource-read-failure', () => '')
  // 错误回执不能证明目录已恢复，也不能清除启动时的读取失败提示。
  function observe(report: ResourceCheck) {
    if (report.missing) directory.value = report.directory ?? ''
    else if (!report.error) directory.value = null
    if (!report.error) failure.value = ''
  }
  return { directory, observe, failure }
}
