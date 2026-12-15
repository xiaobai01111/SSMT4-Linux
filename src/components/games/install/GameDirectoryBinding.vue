<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/input.css'
import 'daisyui/components/select.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import { handledFailure } from '@/diagnostics/operations'
import { errorText, replyValue, type GameInstallStatus, type ProtonReply } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import { gameErrorKey, gameImportIssue } from '@/features/games/error'

const props = defineProps<{
  status: GameInstallStatus, locked: boolean, execute: (action: () => Promise<void>) => Promise<void>,
  bindEntry?: (commit: () => Promise<unknown>) => Promise<void>, entryConflict?: boolean,
}>()
const t = useUiText(), id = useId()
const desktop = window.ssmt4Desktop
const bridge = desktop?.downloads
const choose = desktop?.chooseGamePath
const imported = computed(() => props.status.imported)
const associated = computed(() => props.status.installed?.entryInPrefix === true || imported.value?.associated === true)
const title = computed(() => associated.value ? 'game.import.associate' : 'game.import.title')
const issue = computed(() => gameImportIssue(imported.value?.state))
// 渠道选项只用宿主发布的键；下载安装的默认选项不能代替用户确认。
const channels = computed(() => props.status.importChannels)
const picking = ref(false)
const draft = ref<{ root: string, entry: string, channel: string | null }>()
const confirmation = ref(false)
const cancel = useTemplateRef<HTMLButtonElement>('cancel')
const busy = computed(() => picking.value || props.locked)
const canBind = computed(() => associated.value || channels.value.length > 0)
const canCorrect = computed(() => {
  const row = imported.value, installed = props.status.installed
  if (!row || !['ready', 'missingEntry', 'runtimeMismatch'].includes(row.state)) return false
  return !associated.value || (row.associated && installed?.entryInPrefix === true && row.jobId === installed.jobId)
})
const channel = computed(() => {
  // 更正入口只使用既有绑定的冻结渠道，无需当前下载来源可用。
  if (imported.value) return imported.value.channel
  // C: 关联继续使用安装收据的渠道，即使当前资源已不能读取。
  if (associated.value) return props.status.installed?.channel
  if (channels.value.length === 1) return channels.value[0]
  const key = draft.value?.channel
  if (key != null && channels.value.includes(key)) return key
})

const canSubmit = computed(() => {
  const row = imported.value, form = draft.value
  if (!form || busy.value || channel.value === undefined) return false
  // 登记已正确但自定义路径仍冲突时，允许原样确认，仍须由宿主重新核验文件。
  return !row || (canCorrect.value && form.entry !== '' && (form.entry !== row.entry || props.entryConflict))
})
// 其他窗口变更登记时丢掉旧草稿和确认，避免把它们用到新绑定。
watch([() => props.status.installed?.jobId, () => imported.value?.jobId, () => imported.value?.root, () => imported.value?.entry], () => {
  draft.value = undefined
  confirmation.value = false
}, { flush: 'sync' })
// 访问状态变更时废弃旧入口草稿；用户已主动发起的解除仍针对同一登记。
watch(() => imported.value?.state, () => { draft.value = undefined }, { flush: 'sync' })
// 确认区域默认聚焦取消，不会在连续按回车时撤销绑定。
watch(confirmation, action => { if (action) cancel.value?.focus() }, { flush: 'post' })

function report(cause: unknown, fallback: string) {
  const notice = gameErrorKey(cause) ?? errorText(cause, fallback)
  const text = handledFailure('game_maintenance', cause, { notice, gameId: props.status.gameId, taskId: imported.value?.jobId })
  showNotification('error', t(title.value), t(text))
}

async function pick() {
  if (!choose || busy.value || imported.value) return
  picking.value = true
  try {
    const reply = await choose('directory')
    // 只接收宿主原生对话框的根目录，不从文件名、父目录或 Prefix 推测游戏位置。
    if (reply.status === 'selected') {
      if (imported.value || draft.value?.root === reply.path) return
      draft.value = { root: reply.path, entry: '', channel: draft.value?.channel ?? null }
    } else if (reply.status !== 'canceled') throw reply
  } catch (cause) {
    report(cause, 'game.path.selectionFailed')
  } finally { picking.value = false }
}

function edit() {
  const row = imported.value
  if (row && canCorrect.value) draft.value = { root: row.root, channel: row.channel, entry: row.state === 'missingEntry' ? '' : row.entry }
}

function mutate(action: () => Promise<ProtonReply<unknown>>, fallback: string, syncEntry = false) {
  void props.execute(async () => {
    try {
      const commit = () => replyValue(action(), fallback)
      if (syncEntry && props.bindEntry) await props.bindEntry(commit)
      else await commit()
      draft.value = undefined
    } catch (cause) { report(cause, fallback) }
  })
}

function submit() {
  const form = draft.value, selected = channel.value
  if (!bridge || !canSubmit.value || !form || selected === undefined) return
  const { gameId } = props.status
  const sync = !!form.entry && !associated.value && !imported.value?.prefixLauncher
  mutate(() => bridge.bindGameDirectory(gameId, form.root, selected, form.entry), 'game.import.bindFailed', sync)
}

function forget() {
  const row = imported.value
  if (!bridge || !row || !confirmation.value || busy.value) return
  const { gameId } = props.status
  // 撤销是独立且需确认的操作；尝试错误的入口不会移除现有绑定。
  confirmation.value = false
  mutate(() => bridge.forgetGameDirectory(gameId, row.jobId), 'game.import.forgetFailed')
}

function channelName(key: string) {
  const names = props.status.options?.names?.channels
  return (names && Object.hasOwn(names, key) && names[key]) || key || t('game.release.defaultChannel')
}
</script>

<template>
  <section class="card card-border install-card" :class="{ 'is-offline': imported && imported.state !== 'ready' }" :aria-labelledby="`${id}-title`">
    <h3 :id="`${id}-title`" class="card-title">{{ t(imported ? 'game.import.body' : title) }}</h3>
    <template v-if="imported">
      <p v-if="issue" class="alert alert-soft" :class="['accessDenied', 'unknown'].includes(imported.state) ? 'alert-error' : 'alert-warning'" role="status">{{ t(issue) }}</p>
      <dl class="body-details">
        <dt>{{ t('game.import.root') }}</dt><dd class="technical"><bdi>{{ imported.root }}</bdi></dd>
        <template v-if="!associated">
          <dt>{{ t('game.release.channel') }}</dt><dd><bdi>{{ channelName(imported.channel) }}</bdi></dd>
        </template>
        <template v-if="!associated || imported.entry">
          <dt>{{ t('game.import.entry') }}</dt><dd class="technical"><bdi>{{ imported.entry }}</bdi></dd>
        </template>
        <template v-if="imported.state === 'ready' && imported.windowsPath">
          <dt>{{ t('game.import.windowsPath') }}</dt><dd class="technical"><bdi dir="ltr">{{ imported.windowsPath }}</bdi></dd>
        </template>
      </dl>
      <template v-if="imported.state === 'ready'">
        <p class="editor-help">{{ t(imported.windowsPath ? 'game.import.windowsHint' : associated ? 'game.import.associateHint' : 'game.import.unverified') }}</p>
        <p class="editor-help">{{ t(associated ? 'game.import.relinkAssociated' : 'game.import.relink') }}</p>
      </template>
    </template>
    <p v-else class="editor-help">{{ t(associated ? 'game.import.associateHint' : 'game.import.pickHint') }}</p>
    <p v-if="!canBind && !imported" class="editor-help">{{ t('game.import.sourceUnavailable') }}</p>

    <div v-if="!draft && !confirmation" class="editor-actions">
      <button v-if="canCorrect" type="button" class="btn btn-sm" :disabled="busy" @click="edit">
        {{ t('game.import.correctEntry') }}
      </button>
      <button v-if="imported" type="button" class="btn btn-sm" :disabled="busy" @click="confirmation = true">{{ t('game.import.forget') }}</button>
      <button v-else-if="choose && canBind" type="button" class="btn btn-sm" :disabled="busy" @click="pick">
        <AppIcon name="folder" />{{ t('game.import.chooseFolder') }}
      </button>
    </div>
    <form v-if="draft && !confirmation" class="binding-form" @submit.prevent="submit">
      <div v-if="!imported" class="editor-field">
        <span>{{ t('game.import.selectedRoot') }}</span><bdi class="technical">{{ draft.root }}</bdi>
      </div>
      <label v-if="!imported && !associated && channels.length > 1" class="editor-field">{{ t('game.release.channel') }}
        <select v-model="draft.channel" class="select select-sm" :disabled="busy">
          <option :value="null" disabled>{{ t('game.release.chooseChannel') }}</option>
          <option v-for="key in channels" :key="key" :value="key">{{ channelName(key) }}</option>
        </select>
      </label>
      <label class="editor-field">{{ t('game.import.entry') }}
        <input v-model="draft.entry" type="text" class="input input-sm technical" dir="ltr" :disabled="busy" :aria-describedby="`${id}-entry-hint`" />
        <small :id="`${id}-entry-hint`" class="editor-help">
          {{ t(associated ? 'game.import.associateEntryHint' : imported ? 'game.import.correctEntryHint' : 'game.import.entryHint') }}
          <span v-if="!associated && !imported?.prefixLauncher">{{ t('game.import.syncEntryHint') }}</span>
          <span v-if="!associated">{{ t('game.import.runtimeHint') }}</span>
        </small>
      </label>
      <div class="editor-actions">
        <button type="button" class="btn btn-sm" :disabled="busy" @click="draft = undefined">{{ t('game.common.cancel') }}</button>
        <button v-if="!imported" type="button" class="btn btn-sm" :disabled="busy" @click="pick">{{ t('game.import.reselectFolder') }}</button>
        <button type="submit" class="btn btn-sm btn-primary" :disabled="!canSubmit">
          {{ t(imported ? 'game.import.saveEntry' : associated ? 'game.import.associate' : 'game.import.bind') }}
        </button>
      </div>
    </form>
    <div v-if="confirmation && imported" class="binding-confirm" role="group" :aria-labelledby="`${id}-question`" :aria-describedby="`${id}-target ${id}-warning`">
      <strong :id="`${id}-question`">{{ t('game.import.forgetQuestion') }}</strong>
      <bdi :id="`${id}-target`" class="technical">{{ imported.root }}</bdi>
      <p :id="`${id}-warning`" class="editor-help">{{ t('game.import.forgetWarning') }}</p>
      <div class="editor-actions">
        <button ref="cancel" type="button" class="btn btn-sm" @click="confirmation = false">{{ t('game.common.cancel') }}</button>
        <button type="button" class="btn btn-sm" :disabled="busy" @click="forget">{{ t('game.import.confirmForget') }}</button>
      </div>
    </div>
  </section>
</template>

<style scoped>
.body-details { display: grid; gap: 0.25rem 0.55rem; grid-template-columns: minmax(0, max-content) minmax(0, 1fr); margin: 0; }
.body-details dt { color: var(--book-muted); }
.body-details dd { margin: 0; }
.binding-form, .binding-confirm { display: grid; gap: 0.6rem; }
.binding-confirm { padding: 0.75rem; border: 1px solid var(--book-rule); border-radius: var(--radius-box); }
bdi { overflow-wrap: anywhere; user-select: text; }
@container (max-width: 30rem) { .body-details { grid-template-columns: minmax(0, 1fr); } }
</style>
