import { computed, inject, onScopeDispose, provide, ref, shallowRef, watch, type ComputedRef, type InjectionKey, type Ref } from 'vue'
import type { IpcFailure, ProtonReply } from '@/desktop/bridge'
import type { MetadataBridge, MetadataStatus } from '@/desktop/metadata'
import { diagnosticReference, handledFailure } from '@/diagnostics/operations'
import { browserStorageClosing } from '@/features/storage/browser'
import { isResourceBusy } from '@/shared/metadata-status'

type Reply = ProtonReply<MetadataStatus>
type Page = { pending: () => boolean, blocked: () => boolean, onResult: (reply: Reply | 'cancelled', automatic: boolean) => void }
type Startup = { pending: Ref<boolean>, starting: Ref<boolean>, onResult: (reply: Reply, pageOpen: boolean) => void }
type RetainedReport = { report?: MetadataStatus }
type ManualCheck = RetainedReport & { id: string }
type UnverifiedReport = RetainedReport & { cancelled: boolean }
type CancelState = 'requesting' | 'requested' | 'unavailable'
interface RecoveryCheck {
  check: (report?: MetadataStatus) => void
  cancelCheck: () => Promise<IpcFailure | null | undefined>
  checking: ComputedRef<boolean>
  manualChecking: ComputedRef<boolean>
  cancelState: Ref<CancelState | undefined>
  unverified: Ref<UnverifiedReport | undefined>
  retained: ComputedRef<RetainedReport | undefined>
  observe: (observer: Page) => void
}
const recoveryCheck: InjectionKey<RecoveryCheck> = Symbol('recoveryCheck')

// 真正的恢复问题或待执行的计划交给现有界面，不继续后台复查。
export function shouldRetryResourceCheck(report: MetadataStatus) {
  return report.mode === 'normal' && !report.pending && report.items.some(isResourceBusy)
}

function disconnected(cause: unknown, notice: string): IpcFailure {
  // IPC 断开时主进程可能来不及发出诊断；留下编号交给页面或启动通知。
  const error = handledFailure('resources_check', cause, { notice, phase: 'metadata_check' })
  return { error, operationId: diagnosticReference(error) }
}

function createRecoveryCheck(bridge?: MetadataBridge, startup?: Startup): RecoveryCheck {
  const page = shallowRef<Page>()
  const running = ref(false)
  const checkFailed = ref(false)
  const checking = computed(() => running.value || !!startup?.starting.value)
  const manual = shallowRef<ManualCheck>()
  const unverified = shallowRef<UnverifiedReport>()
  const cancelState = ref<CancelState>()
  const manualChecking = computed(() => !!manual.value)
  // 显示检查前的报告不表示它仍能授权恢复；手工检查及未核验阶段共用这份快照。
  const retained = computed(() => manual.value ?? unverified.value)
  let active = true

  function check(job?: ManualCheck) {
    if (!bridge || checking.value) return
    running.value = true
    manual.value = job
    const observer = page.value
    // 仅手工检查携带停止令牌；后台仍走原来的观测流程。
    void Promise.resolve().then(() => job ? bridge.check(job.id) : bridge.check())
      .catch(cause => disconnected(cause, 'dataRecovery.error.check'))
      .then(reply => {
        if (!active || browserStorageClosing()) return
        // 自动检查只通知发起它的页面，手工检查由检查结束时打开的页面接收。
        const current = job || observer === page.value ? page.value : undefined
        checkFailed.value = !reply || !('value' in reply)
        const cancelled = !!job && !!reply && 'error' in reply && reply.errorCode === 'METADATA_CHECK_CANCELLED'
        if (!checkFailed.value) unverified.value = undefined
        else if (job) unverified.value = { report: job.report, cancelled }
        if (cancelled) {
          current?.onResult('cancelled', false)
          return
        }
        current?.onResult(reply, !job)
        // 成功的手工校验也能关闭启动告警，但取消不改变启动结果。
        if (startup && (startup.pending.value || (reply && 'value' in reply && reply.value.mode === 'normal'))) {
          startup.onResult(reply, !!current)
        }
      }).finally(() => {
        // 停止请求不是终态；忙碌与令牌都在检查回执处理完后释放。
        running.value = false
        manual.value = undefined
        cancelState.value = undefined
      })
  }

  async function cancelCheck() {
    const job = manual.value
    if (!bridge || !job || cancelState.value) return
    cancelState.value = 'requesting'
    const reply = await Promise.resolve().then(() => bridge.cancelCheck(job.id))
      .catch(cause => disconnected(cause, 'dataRecovery.error.cancelCheck'))
    // 检查可以先结算；上一笔停止请求不得覆盖新检查的状态。
    if (manual.value !== job) return
    if (reply && 'value' in reply) {
      cancelState.value = reply.value.requested ? 'requested' : 'unavailable'
    } else {
      cancelState.value = undefined
      return reply
    }
  }

  // 手工校验与启动重查共用一笔请求；有待提交的选择、确认框或其他操作时不更换报告。
  const canFollow = () => !checkFailed.value && !checking.value && !page.value?.blocked()
    && (startup?.pending.value || page.value?.pending())
  watch(canFollow, (needed, _previous, onCleanup) => {
    if (!bridge || !needed) return
    const timer = window.setTimeout(() => {
      if (canFollow() && !browserStorageClosing()) check()
    }, 1000)
    onCleanup(() => window.clearTimeout(timer))
  })
  onScopeDispose(() => { active = false })

  // 离开设置页只撤销本页的等待，尚未结算的检查仍由窗口持有。
  function observe(observer: Page) {
    page.value = observer
    onScopeDispose(() => { if (page.value === observer) page.value = undefined })
  }

  return {
    // 令牌对应一次手工检查，不随页面挂载或旧报告重用。
    check: report => check({ id: crypto.randomUUID(), report }),
    cancelCheck, checking, manualChecking, cancelState, unverified, retained, observe,
  }
}

export function provideRecoveryCheck(bridge: MetadataBridge | undefined, startup: Startup) {
  provide(recoveryCheck, createRecoveryCheck(bridge, startup))
}

export function useRecoveryCheck(bridge?: MetadataBridge) {
  return inject(recoveryCheck, undefined) ?? createRecoveryCheck(bridge)
}
