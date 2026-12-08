<script setup lang="ts">
import 'daisyui/components/button.css'
import { errorText, replyValue, type GameDirectoryUpdatePage, type GameInstallStatus } from '@/desktop/bridge'
import { formatBytes } from '@/features/downloads/jobs'
import { gameErrorKey } from '@/features/games/error'

const props = defineProps<{
  status: GameInstallStatus, disabled: boolean, refresh: (gameId: string) => Promise<void>,
  startLauncher?: (jobId: string) => Promise<void>, launcherBusy?: boolean, showLauncher?: boolean,
}>()
const t = useUiText(), id = useId()
const prefix = 'dataRecovery.gameVerify.'
const bridge = import.meta.client ? window.ssmt4Desktop?.downloads : undefined
const installed = computed(() => props.status.installed)
const plan = computed(() => props.status.repair?.jobId === installed.value?.jobId ? props.status.repair : null)
const active = computed(() => plan.value?.phase === 'checking' || plan.value?.phase === 'applying')
const review = computed(() => plan.value?.phase === 'ready' || plan.value?.phase === 'interrupted')
const previewToken = computed(() => review.value ? plan.value?.token : undefined)
const launcher = computed(() => installed.value?.online && (installed.value.entryInPrefix || installed.value.prefixLauncher))
const supported = [bridge?.repairPreview, bridge?.repairApply, bridge?.repairCancel, bridge?.repairFiles].every(method => typeof method === 'function')
const pending = ref(false), offset = ref(0), retry = ref(0)
const commandError = ref(''), filesError = ref('')
const page = shallowRef<GameDirectoryUpdatePage>()
const canApply = computed(() => review.value && page.value && page.value.total === plan.value?.missingFiles)
const showPublisher = computed(() => plan.value?.phase === 'publisherOnly' || (props.showLauncher && launcher.value))
const canCancel = computed(() => active.value || review.value)
const progress = computed(() => active.value ? plan.value?.progress : undefined)
const pageSize = 100

// 不沿用另一轮的页码；计划进入应用阶段后也撤下旧的确认范围。
watch(previewToken, () => { offset.value = 0 }, { flush: 'sync' })
watch([previewToken, offset, retry], async ([token, start], _, onCleanup) => {
  page.value = undefined
  filesError.value = ''
  const jobId = installed.value?.jobId
  if (!token || !jobId || !supported || !bridge) return
  let current = true
  onCleanup(() => { current = false })
  try {
    const result = await replyValue(bridge.repairFiles(props.status.gameId, jobId, token, start), prefix + 'filesUnavailable')
    if (!current) return
    if (result.total !== plan.value?.missingFiles) throw new Error(prefix + 'filesUnavailable')
    page.value = result
  } catch (cause) {
    if (current) filesError.value = errorText(cause, prefix + 'filesUnavailable')
  }
}, { immediate: true })

async function send(action: 'preview' | 'apply' | 'cancel') {
  const { gameId } = props.status, jobId = installed.value?.jobId, token = plan.value?.token
  if (!supported || !bridge || !jobId || props.disabled || pending.value) return
  if (action === 'preview' ? active.value || review.value : !token || !(action === 'apply' ? canApply.value : canCancel.value)) return
  pending.value = true
  commandError.value = ''
  try {
    const result = await replyValue(action === 'preview' ? bridge.repairPreview(gameId, jobId)
      : action === 'apply' ? bridge.repairApply(gameId, jobId, token!) : bridge.repairCancel(gameId, jobId, token!), prefix + 'commandUnavailable')
    if (result.ok !== true) throw new Error(prefix + 'commandUnavailable')
  } catch (cause) {
    commandError.value = gameErrorKey(cause) ?? errorText(cause, prefix + 'commandUnavailable')
  } finally {
    // 受理不代表执行成功：始终读取登记和当前计划，包括显式取消的最终状态。
    await props.refresh(gameId)
    pending.value = false
  }
}
</script>

<template>
  <div v-if="installed" class="min-w-0 space-y-2 text-sm break-words">
    <p>{{ t(prefix + 'repairScope') }}</p>
    <button v-if="supported && !active && !review && plan?.phase !== 'publisherOnly'" type="button" class="btn btn-sm managed-repair-preview"
      :disabled="disabled || pending" @click="send('preview')">{{ t(prefix + 'preview') }}</button>
    <p v-else-if="!supported" role="status">{{ t(prefix + 'unsupported') }}</p>

    <div v-if="plan" role="status">
      <p :data-repair-phase="plan.phase === 'ready' && !page ? undefined : plan.phase">{{ t(prefix + 'repair.' + plan.phase, { n: plan.missingFiles?.toLocaleString() ?? '' }) }}</p>
      <p v-if="plan.error && plan.phase !== 'publisherOnly'"><bdi>{{ plan.error }}</bdi></p>
      <template v-if="progress">
        <p>{{ t('game.update.progress.' + progress.stage) }} · {{ progress.stage === 'downloading'
          ? t('game.update.progress.bytes', { done: formatBytes(progress.completed), total: formatBytes(progress.total) })
          : `${progress.completed.toLocaleString()} / ${progress.total.toLocaleString()}` }}</p>
        <p v-if="progress.currentFile"><bdi>{{ progress.currentFile }}</bdi></p>
      </template>
    </div>
    <template v-if="review && plan">
      <dl class="space-y-1">
        <div><dt class="font-semibold">{{ t(prefix + 'destination') }}</dt><dd><bdi>{{ installed.gameDir }}</bdi></dd></div>
        <div><dt class="font-semibold">{{ t('game.release.channel') }}</dt><dd><bdi>{{ installed.channel || t('game.release.defaultChannel') }}</bdi></dd></div>
        <div><dt class="font-semibold">{{ t('game.release.quality') }}</dt><dd><bdi>{{ installed.quality || t('game.release.defaultQuality') }}</bdi></dd></div>
        <div><dt class="font-semibold">{{ t('game.release.version') }}</dt><dd><bdi>{{ plan.version }}</bdi></dd></div>
        <div v-if="plan.downloadBytes !== undefined"><dt class="font-semibold">{{ t(prefix + 'transfer') }}</dt><dd>{{ formatBytes(plan.downloadBytes) }}</dd></div>
      </dl>
      <p v-if="filesError" role="status">{{ t(filesError) }}
        <button class="btn btn-xs" type="button" @click="retry++">{{ t('game.common.retry') }}</button>
      </p>
      <template v-else-if="page">
        <ul class="max-h-40 list-disc overflow-auto pl-5" :aria-label="t(prefix + 'missingFiles')">
          <li v-for="file in page.items" :key="file.path"><bdi>{{ file.path }}</bdi></li>
        </ul>
        <div v-if="page.total > pageSize" class="space-x-2">
          <button class="btn btn-xs" type="button" :disabled="offset === 0" @click="offset -= pageSize">{{ t(prefix + 'previous') }}</button>
          <span>{{ `${offset + 1}–${offset + page.items.length} / ${page.total}` }}</span>
          <button class="btn btn-xs" type="button" :disabled="offset + pageSize >= page.total" @click="offset += pageSize">{{ t(prefix + 'next') }}</button>
        </div>
      </template>
      <p v-else role="status">{{ t(prefix + 'readingFiles') }}</p>
      <p :id="id">{{ t(prefix + 'confirmation') }}</p>
      <button class="btn btn-sm managed-repair-apply" type="button" :disabled="disabled || pending || !canApply"
        :aria-describedby="id" @click="send('apply')">{{ t(prefix + (plan.phase === 'interrupted' ? 'resume' : 'apply')) }}</button>
    </template>
    <button v-if="supported && canCancel" class="btn btn-sm managed-repair-cancel" type="button"
      :disabled="disabled || pending" @click="send('cancel')">{{ t(prefix + 'cancel') }}</button>
    <template v-if="showPublisher">
      <button v-if="launcher && startLauncher" class="btn btn-sm managed-repair-launcher" type="button"
        :disabled="disabled || pending || active || launcherBusy" @click="startLauncher(installed.jobId)">{{ t(prefix + 'openLauncher') }}</button>
      <p v-else>{{ t(prefix + 'launcherUnavailable') }}</p>
    </template>
    <p v-if="commandError" role="status">{{ t(commandError) }}</p>
  </div>
</template>
