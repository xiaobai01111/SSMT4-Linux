<script setup lang="ts">
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/input.css'
import 'daisyui/components/toggle.css'
import { cacheValue, type CacheBridge, type CachePolicy, type CachePolicySnapshot } from '@/features/storage/cache'
import { configPublicationNotice, configReadOnlyNotice, handledFailure, pollRecovered } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'

const props = defineProps<{ bridge: CacheBridge }>()
const t = useUiText()
const fields = [
  { key: 'enabled', kind: 'switch', label: 'cache.policy.enabled', hint: 'cache.policy.enabledHint' },
  { key: 'limitGiB', kind: 'number', label: 'cache.policy.limit', unit: null, hint: 'cache.policy.limitHint' },
  { key: 'retentionDays', kind: 'number', label: 'cache.policy.retention', unit: 'cache.policy.days', hint: 'cache.policy.retentionHint' },
  { key: 'onStartup', kind: 'switch', label: 'cache.policy.onStartup', hint: 'cache.policy.onStartupHint' },
] as const
type Draft = Omit<CachePolicy, 'limitGiB' | 'retentionDays'> & { limitGiB: string, retentionDays: string }
const snapshot = shallowRef<CachePolicySnapshot>()
const draft = ref<Draft>()
const busy = ref(false)
const saving = ref(false)
const readError = ref('')
const invalid = 'cache.policy.invalidInteger'

// 字段共用宿主的 u32 范围，文本编辑不接受科学计数或浮点写法。
function uint32(value: string) {
  if (!/^[0-9]+$/.test(value)) return null
  const number = Number(value)
  return Number.isInteger(number) && number <= 0xffffffff ? number : null
}

function parse(value: Draft): CachePolicy | undefined {
  const limitGiB = uint32(value.limitGiB), retentionDays = uint32(value.retentionDays)
  if (limitGiB === null || retentionDays === null) return undefined
  return { enabled: value.enabled, limitGiB, retentionDays, onStartup: value.onStartup }
}

function same(left: CachePolicy | null, right: CachePolicy) {
  return left !== null && fields.every(({ key }) => left[key] === right[key])
}

const parsed = computed(() => draft.value && parse(draft.value))
const changed = computed(() => parsed.value && snapshot.value && !same(snapshot.value.saved, parsed.value))
const restart = computed(() => snapshot.value?.saved && !same(snapshot.value.active, snapshot.value.saved))
const validationId = 'cache-policy-validation'
useFeedbackNotice(() => readError.value ? {
  type: 'error', title: t('cache.policy.title'), text: readError.value, windowScope: true,
  action: { label: t('cache.retry'), run: () => exchange(), disabled: () => busy.value },
} : undefined)
useFeedbackNotice(() => {
  const policy = snapshot.value
  if (!policy) return
  const messages: string[] = []
  if (policy.saved === null) messages.push(policy.savedIssue, t('cache.policy.defaultsLoaded'))
  if (policy.activeIssue) {
    messages.push(t('cache.policy.activeUnavailable'))
    if (policy.saved !== null || policy.activeIssue !== policy.savedIssue) messages.push(policy.activeIssue)
  }
  if (messages.length) return { type: 'error', title: t('cache.policy.title'), text: messages.join('\n'), persistent: true }
})
useFeedbackNotice(() => draft.value && !parsed.value ? {
  type: 'error', title: t('cache.policy.title'), text: t(invalid), id: validationId, windowScope: true,
} : undefined)
useFeedbackNotice(() => restart.value ? {
  type: 'warning', title: t('cache.policy.restart'), text: t('cache.policy.restartHint'),
} : undefined)

function issueNotice(phase: 'saved' | 'active', issue: string | null) {
  if (issue) return handledFailure('cache_policy_read', issue, { notice: issue, phase, polling: true })
  pollRecovered('cache_policy_read', { phase })
  return null
}

function showSnapshot(reply: CachePolicySnapshot) {
  const activeIssue = issueNotice('active', reply.activeIssue)
  // 若磁盘和生效快照报告同一个坏字段，只归档一次并复用编号。
  const savedIssue = issueNotice('saved', reply.saved === null && reply.savedIssue !== reply.activeIssue ? reply.savedIssue : null)
  snapshot.value = reply.saved === null
    ? { ...reply, activeIssue, savedIssue: savedIssue ?? activeIssue ?? reply.savedIssue }
    : { ...reply, activeIssue }
  const { limitGiB, retentionDays, ...switches } = reply.saved === null ? reply.defaults : reply.saved
  // 优先展示已保存的策略。明确损坏时显示宿主提供的默认草稿，可以直接提交修复。
  draft.value = { ...switches, limitGiB: String(limitGiB), retentionDays: String(retentionDays) }
  readError.value = ''
}

async function exchange(policy?: CachePolicy) {
  if (busy.value) return
  busy.value = true
  saving.value = policy !== undefined
  try {
    showSnapshot(cacheValue(await (policy ? props.bridge.savePolicy(policy) : props.bridge.policy())))
  } catch (cause) {
    // 写入失败保留草稿和本次启动的生效状态，方便直接重试。
    const fallback = policy ? 'cache.policy.saveFailed' : 'cache.policy.readFailed'
    const published = policy && configPublicationNotice(cause)
    const problem = published || (policy && configReadOnlyNotice(cause)) || fallback
    const notice = handledFailure(policy ? 'cache_policy_save' : 'cache_policy_read', cause, t(problem))
    if (published) {
      const actual = await props.bridge.policy().catch(() => null)
      if (actual && 'value' in actual) showSnapshot(actual.value)
      else {
        snapshot.value = draft.value = undefined
        readError.value = t('configSave.unconfirmed')
      }
    }
    if (policy) showNotification(published ? 'warning' : 'error', t('cache.policy.title'), notice)
    else readError.value = notice
  } finally { busy.value = false; saving.value = false }
}

function save() {
  if (changed.value && parsed.value) void exchange(parsed.value)
}
onMounted(() => exchange())
</script>

<template>
  <section class="card card-border policy" aria-labelledby="cache-policy-title" :aria-busy="busy">
    <div class="card-body">
      <form novalidate @submit.prevent="save">
        <header>
          <h3 id="cache-policy-title" class="card-title">{{ t('cache.policy.title') }}</h3>
          <button v-if="draft" type="submit" class="btn btn-sm" :disabled="!changed || busy">
            {{ t(saving ? 'cache.policy.saving' : 'cache.policy.save') }}
          </button>
        </header>
        <p v-if="!draft && busy" class="muted" role="status">{{ t('cache.loading') }}</p>

        <div v-if="draft" class="policy-grid">
          <div v-for="field in fields" :key="field.key" class="policy-field">
            <div class="field-heading">
              <label :for="`cache-policy-${field.key}`">{{ t(field.label) }}</label>
              <input v-if="field.kind === 'switch'" :id="`cache-policy-${field.key}`" v-model="draft[field.key]"
                :disabled="busy" :aria-describedby="`cache-policy-${field.key}-hint`" type="checkbox" role="switch" class="toggle toggle-sm">
            </div>
            <p :id="`cache-policy-${field.key}-hint`" class="muted">{{ t(field.hint) }}</p>
            <div v-if="field.kind === 'number'" class="field-input">
              <input :id="`cache-policy-${field.key}`" v-model.trim="draft[field.key]" :disabled="busy" type="text"
                inputmode="numeric" class="input input-sm" :aria-invalid="uint32(draft[field.key]) === null"
                :aria-describedby="`cache-policy-${field.key}-hint${uint32(draft[field.key]) === null ? ' ' + validationId : ''}`">
              <span class="muted">{{ field.unit ? t(field.unit) : 'GiB' }}</span>
            </div>
          </div>
        </div>
      </form>
    </div>
  </section>
</template>

<style scoped>
.policy { background: var(--appearance-card); border-color: var(--appearance-border); }
.card-body { padding: 1rem; }
form { display: grid; gap: 0.625rem; }
header, .field-heading, .field-input { display: flex; flex-wrap: wrap; gap: 0.5rem; align-items: center; }
header, .field-heading { justify-content: space-between; }
.card-title { margin: 0; font-size: 1rem; }
.muted { font-size: 0.8125rem; color: var(--appearance-muted); }
.policy-grid { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 0.75rem; }
.policy-field { display: grid; align-content: start; gap: 0.4rem; padding: 0.75rem; border: 1px solid var(--appearance-border);
  border-radius: var(--radius-box); background: light-dark(#f6f7f9, #16181b); }
.field-input { margin-block-start: 0.35rem; }
.field-input input { inline-size: min(8rem, 100%); font-variant-numeric: tabular-nums; }
@container (max-width: 51rem) { .policy-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
@container (max-width: 22rem) { .policy-grid { grid-template-columns: minmax(0, 1fr); } }
</style>
