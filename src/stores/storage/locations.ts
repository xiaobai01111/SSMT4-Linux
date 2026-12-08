import { diagnosticSuffix, handledFailure } from '@/diagnostics/operations'
import { volumeReason } from '@/shared/metadata-status'
import { showNotification } from '@/features/feedback/notifications'
import { defineStore } from 'pinia'
import { computed, ref, shallowRef } from 'vue'
import { useUiText, type UiTranslator } from '@/composables/useUiText'
import type { StorageCommand, StorageSnapshot } from '@/desktop/bridge'

// 参数名由宿主拒绝原因决定。无法确定原因或缺少参数时仍显示原始诊断。
const storageKeys = {
  STORAGE_OPERATION_FAILED: ['storage.operationFailed'],
  STORAGE_CHOOSE_OWNED_EMPTY_DIRECTORY: ['storage.chooseOwnedEmptyDirectory'],
  STORAGE_DOWNLOAD_SERVICE_BUSY: ['storage.downloadServiceBusy'],
  STORAGE_DIRECTORIES_OVERLAP: ['storage.directoriesOverlap'],
  STORAGE_RESERVED_DIRECTORIES: ['storage.reservedDirectories'],
  STORAGE_DESTINATION_CHANGED: ['storage.destinationChanged'],
  STORAGE_DESTINATION_NOT_EMPTY: ['storage.destinationNotEmpty', 'path'],
  STORAGE_DESTINATION_CONTAINS_OTHER_DATA: ['storage.destinationContainsOtherData', 'path'],
  STORAGE_UNFINISHED_DOWNLOAD: ['storage.unfinishedDownload', 'path'],
  STORAGE_ARCHIVE_INCOMPLETE: ['storage.archiveIncomplete', 'reason'],
} as const

type StorageFailure = Pick<StorageSnapshot, 'error' | 'errorCode' | 'errorParams' | 'operationId'>

function localizedStorageError({ errorCode, errorParams }: StorageFailure, t: UiTranslator) {
  const volume = volumeReason(errorCode)
  if (volume) return t(volume)
  if (!errorCode || !Object.hasOwn(storageKeys, errorCode)) return
  const [key, parameter] = storageKeys[errorCode as keyof typeof storageKeys]
  if (!parameter) return t(key)
  const value = errorParams?.[parameter]
  if (typeof value === 'string') return t(key, { [parameter]: value })
}

function storageError(failure: StorageFailure, t: UiTranslator) {
  const { error, operationId } = failure
  if (!error) return ''
  const inline = diagnosticSuffix.exec(error)?.[0]
  // 快照可能独立保存诊断号；已有后缀时沿用原号，不重复附加。
  const standalone = !inline && operationId ? diagnosticSuffix.exec(` [诊断 ${operationId}]`)?.[0] ?? '' : ''
  const localized = localizedStorageError(failure, t)
  return localized ? localized + (inline ?? standalone) : error + standalone
}

export const useStorageStore = defineStore('storage-locations', () => {
  // 浏览器没有本地目录桥，页面可直接说明这些操作需要桌面应用。
  const desktop = typeof window === 'undefined' ? undefined : window.ssmt4Desktop
  const t = useUiText()
  const snapshot = shallowRef<StorageSnapshot | null>(null)
  const busy = ref(false)
  const readFailure = ref('')

  // 快照中的错误来自上次启动时的迁移，不是本次设置请求被拒绝。
  const readError = computed(() => {
    const state = snapshot.value
    return readFailure.value || (state ? storageError(state, t) : '')
  })

  // 读取失败留在设置页供重试；写入失败的反馈即使离开该页也应可见。
  function reportFailure(action: StorageCommand[0], failure: string) {
    if (action === 'read') readFailure.value = failure
    else showNotification('error', t('storage.title'), failure)
  }

  async function run(...command: StorageCommand) {
    // 文件选择器尚未关闭时不接受下一次点击，避免把目标配给另一行。
    if (!desktop || busy.value) return
    busy.value = true
    const action = command[0]
    const fallback = t('storage.operationFailed')
    try {
      // 系统选择器可以取消，当前目录和待迁移目录始终以助手返回的快照为准。
      const reply = await desktop.storage(...command)
      if (!reply) return reportFailure(action, fallback)
      // 拒绝写入也可附带新的宿主状态。先采纳快照，再展示该命令自己的失败。
      if ('state' in reply) {
        snapshot.value = reply.state
        readFailure.value = ''
      }
      if ('error' in reply) reportFailure(action, handledFailure('storage_change', reply, { notice: storageError(reply, t), phase: action }))
    } catch (cause) {
      reportFailure(action, handledFailure('storage_change', cause, { notice: fallback, phase: action }))
    } finally {
      busy.value = false
    }
  }

  return { available: Boolean(desktop), snapshot, readFailure, readError, busy, run }
})
