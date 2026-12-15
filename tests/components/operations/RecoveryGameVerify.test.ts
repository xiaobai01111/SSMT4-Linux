import { expect, test, vi } from 'vitest'
import { h, nextTick, ref } from 'vue'
import RecoveryGameVerify from '@/components/settings/maintenance/recovery/RecoveryGameVerify.vue'
import type { GameVerificationReceipt, MetadataItem } from '@/desktop/bridge'
import { button, t } from '../settings/fixtures'
import { mountSurface } from '../support/mount'
import { installed, installStatus } from '../games/fixtures'

const prefix = 'dataRecovery.gameVerify.'
// 安装号超出 JS 安全整数，校验和轮询必须原样传递字符串。
const job = '9007199254740993'
const item = { id: 'installed', key: `fixture/${job}`, kind: 'installed-game', state: 'unavailable', generation: 2,
  fields: [], actions: [], verifyGame: { game: 'fixture', job } } satisfies MetadataItem
const running = { action: 'verify', phase: 'running', jobId: job, runId: '4', verifiedFiles: null, error: null } satisfies GameVerificationReceipt

function mountGameVerify(gameVerification?: object) {
  // 救援视图没有通用 downloads 桥，也不能把校验混成元数据确认。
  return mountSurface(RecoveryGameVerify, {
    props: { item, disabled: false }, globals: { ssmt4Desktop: { recovery: true, gameVerification } },
  })
}

test('受理后独立跟踪相同游戏、安装号和运行号，文件坏了不报告元数据结果', async () => {
  // 宿主先受理，文件不符只在同一运行号的后续回执出现。
  const start = vi.fn(async () => ({ value: running }))
  const status = vi.fn(async () => ({ value: { ...running, phase: 'failed', error: 'game.exe [诊断 fixture]',
    errorCode: 'GAME_VERIFY_FILE_MISMATCH' } satisfies GameVerificationReceipt }))
  const { root } = await mountGameVerify({ start, status })
  vi.useFakeTimers()
  const verify = button(root, prefix + 'action')
  verify.click()
  await nextTick()
  expect(verify.disabled).toBe(true)
  expect(root.querySelector('[role="status"]')?.textContent).toContain(t('game.maintenance.verifying'))
  expect(start).toHaveBeenCalledExactlyOnceWith('fixture', job)
  // 按实际轮询周期推进时间，避免将受理回执当成校验结论。
  await vi.advanceTimersByTimeAsync(1000)
  expect(status).toHaveBeenCalledExactlyOnceWith('fixture', job, running.runId)
  const result = root.querySelector('[data-game-verify-result="mismatch"]')
  expect(result?.textContent).toContain(t(prefix + 'mismatch'))
  expect(result?.textContent).toContain('game.exe [诊断 fixture]')
  expect(verify.disabled).toBe(false)
})

test('安装代次改变后不会显示旧校验结果，非逐安装行不提供校验', async () => {
  // 故意让受理回执晚于报告换代，确保旧任务不会接管新安装行。
  const receipt = Promise.withResolvers<{ value: GameVerificationReceipt }>()
  const start = vi.fn(() => receipt.promise)
  const status = vi.fn()
  const row = ref<MetadataItem>(item), disabled = ref(true)
  const { root } = await mountSurface({ setup: () => () => h(RecoveryGameVerify, { item: row.value, disabled: disabled.value }) }, {
    globals: { ssmt4Desktop: { gameVerification: { start, status } } },
  })
  // 操作被禁用时即使触发按钮，也不允许提交原安装号。
  button(root, prefix + 'action').click()
  expect(start).not.toHaveBeenCalled()
  disabled.value = false
  await nextTick()
  button(root, prefix + 'action').click()
  row.value = { ...item, key: 'fixture/3', verifyGame: { game: 'fixture', job: '3' } }
  receipt.resolve({ value: running })
  await nextTick()
  expect(root.querySelector('[data-game-verify-result]')).toBeNull()
  expect(status).not.toHaveBeenCalled()
  // 汇总行没有单次安装所需的精确身份。
  row.value = { ...item, key: '*', verifyGame: undefined }
  await nextTick()
  expect(root.querySelector('.issue-game-verify')).toBeNull()
})

test('下载通道不可用时按错误码翻译，保留失败回执给出的诊断号', async () => {
  const errorCode = 'DOWNLOAD_NOT_READY'
  // 校验通过同一条通道发出，但此时不能推断任何文件检查结果。
  const start = vi.fn(async () => ({ error: errorCode, errorCode, operationId: 'a-1-b' }))
  const { root } = await mountGameVerify({ start })
  button(root, prefix + 'action').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('download.failure.notReady') + ' [诊断 a-1-b]'))
  expect(root.textContent).not.toContain(errorCode)
})

test('桥不可用时给出下一步，不把无法检查说成文件不匹配', async () => {
  // 普通与救援窗口提供的桥不同；缺桥不是坏文件的证据。
  const { root } = await mountGameVerify()
  button(root, prefix + 'action').click()
  await nextTick()
  expect(root.querySelector('[data-game-verify-result="unavailable"]')?.textContent).toContain(t(prefix + 'unavailable'))
  expect(root.querySelector('[data-game-verify-result="mismatch"]')).toBeNull()
})

test('异常行只显示与报告同一安装代次的补件入口，并让记录校验独立', async () => {
  // 游戏 ID 相同但安装号不同，不得借新安装授权旧报告的补件。
  const gameStatus = vi.fn(async () => ({ value: installStatus({ gameId: 'fixture', installed }) }))
  const repairPreview = vi.fn()
  const { root } = await mountSurface(RecoveryGameVerify, {
    props: { item, disabled: false }, globals: { ssmt4Desktop: { downloads: { gameStatus, repairPreview } } },
  })
  button(root, prefix + 'openTools').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t(prefix + 'registrationUnavailable')))
  expect(gameStatus).toHaveBeenCalledExactlyOnceWith('fixture')
  expect(root.querySelector('.managed-repair-preview')).toBeNull()
  expect(repairPreview).not.toHaveBeenCalled()
  // 拒绝补件不应连带禁用独立的只读完整性校验。
  expect(button(root, prefix + 'action').disabled).toBe(false)
})
