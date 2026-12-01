import type { OnboardingSnapshot } from '@/desktop/bridge'
import { handledFailure } from '@/diagnostics/operations'

export function useOnboarding(recovery: Ref<boolean>) {
  const router = useRouter()
  const desktop = import.meta.client ? window.ssmt4Desktop : undefined
  const onboarding = desktop?.onboarding
  // 构建模式只决定独立网页预览；桌面模式由宿主的预加载桥决定。
  const preview = import.meta.env.DEV && !desktop
  const gated = Boolean(onboarding || preview)
  const snapshot = shallowRef<OnboardingSnapshot>()
  // 完成请求单独记录处理中与错误，不影响可继续阅读的当前页。
  const saving = ref(false)
  const completionError = ref('')
  const save = desktop?.completeOnboarding
  const failure = ref('')
  const ready = computed(() => !gated || snapshot.value?.status === 'completed')
  const t = useUiText()

  function report(cause: unknown) {
    failure.value = handledFailure('onboarding_read', cause, 'onboarding.unavailable')
  }
  async function readStatus() {
    failure.value = ''
    if (onboarding) {
      try {
        const reply = await onboarding()
        // 保留宿主诊断号；缺少回执不能当作新建或已完成的档案。
        if (!reply || 'error' in reply) throw new Error(reply?.error ?? '初始化状态读取被拒绝', { cause: reply })
        snapshot.value = reply
      } catch (cause) {
        report(cause)
      }
    }
    // 已完成的档案应保留初始深链；网页预览没有活动数据库，永不以本地存储放行。
    if (!ready.value && router.currentRoute.value.fullPath !== '/') await router.replace('/').catch(report)
  }

  async function complete() {
    // 路由守卫使用状态回执，同一时间只允许一次完成请求。
    if (!save || saving.value || snapshot.value?.status !== 'started') return
    saving.value = true
    completionError.value = ''
    try {
      const reply = await save()
      // 仅已提交的真实回执放行业务路由；保存失败保留整份确认报告供重试。
      if (!reply || 'error' in reply || reply.status !== 'completed') throw reply
      snapshot.value = reply
    } catch (cause) {
      completionError.value = handledFailure('onboarding_complete', cause, 'onboarding.ready.failure')
    } finally {
      saving.value = false
    }
  }
  if (gated) {
    // 业务页尚未挂载时，也拦截前进、后退和手输 Hash。
    onScopeDispose(router.beforeEach(to => recovery.value || ready.value || to.fullPath === '/' || { path: '/', replace: true }))
    onMounted(() => { if (!recovery.value) return readStatus() })
    useFeedbackNotice(() => failure.value ? {
      type: 'error', title: 'SSMT4-Linux', text: t(failure.value), persistent: true,
      action: { label: t('settings.retry'), run: readStatus },
    } : undefined)
  }
  return { ready, snapshot, failure, preview, saving, completionError, canComplete: Boolean(save), complete }
}
