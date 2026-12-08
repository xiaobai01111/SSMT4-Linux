<script setup lang="ts">
import 'daisyui/components/button.css'
import { errorText, replyValue, type MetadataItem } from '@/desktop/bridge'
import { gameResultError } from '@/features/games/maintenance'
import GameManagedRepair from '@/components/games/install/GameManagedRepair.vue'

const props = defineProps<{ item: MetadataItem, disabled: boolean }>()
const t = useUiText()
const prefix = 'dataRecovery.gameVerify.'
const eligibleStates = new Set(['unavailable', 'corrupted', 'missing', 'changed'])
const maxId = '9223372036854775807'
const validId = (id: string) => /^[1-9][0-9]{0,18}$/.test(id) && (id.length < 19 || id <= maxId)
const target = computed(() => {
  const { kind, key, state, source } = props.item
  if (kind !== 'installed-game' || !eligibleStates.has(state) || (source && source !== 'trusted') || props.item.repairableGameEvidence) return undefined
  const [game, job, extra] = key.split('/')
  if (game && /^[a-z0-9_-]{1,96}$/.test(game) && job && validId(job) && extra === undefined) return { key, game, job }
})

const tools = ref(false)
const canReadInstall = import.meta.client && typeof window.ssmt4Desktop?.downloads?.gameStatus === 'function'
const game = computed(() => tools.value ? target.value?.game : undefined)
const { status, reading, readError, refresh } = useGameInstallStatus(() => game.value)
const exactStatus = computed(() => status.value?.gameId === target.value?.game && status.value?.installed?.jobId === target.value?.job
  ? status.value : null)
const { publisherAvailable, phase, startPublisher } = useGameStart(
  () => exactStatus.value ? { id: exactStatus.value.gameId, name: exactStatus.value.gameId } : undefined, () => true,
)
const busy = computed(() => reading.value || exactStatus.value?.maintenance?.phase === 'running'
  || ['checking', 'applying'].includes(exactStatus.value?.externalUpdate?.phase ?? ''))

const result = ref<'running' | 'complete' | 'mismatch' | 'failed' | 'interrupted' | 'unavailable'>()
const detail = ref('')
let attempt = 0, timer: number | undefined

function reset() {
  // 刷新报告换了安装代次或离开此行，只丢弃观察；不会取消已受理的校验。
  attempt++
  window.clearTimeout(timer)
  result.value = undefined
  detail.value = ''
}
watch(() => target.value?.key, reset, { flush: 'sync' })
watch(() => target.value?.key, () => { tools.value = false }, { flush: 'sync' })
onBeforeUnmount(reset)

async function verify() {
  if (props.disabled || !target.value || result.value === 'running') return
  reset()
  const id = attempt, { game, job } = target.value
  const bridge = window.ssmt4Desktop?.gameVerification
  if (!bridge) { result.value = 'unavailable'; return }

  // 即使同一安装紧接着又校验一次，也只读取这次受理的持久运行号。
  async function follow(api: NonNullable<typeof bridge>, run?: string) {
    try {
      const receipt = await replyValue(run ? api.status(game, job, run) : api.start(game, job), '')
      if (id !== attempt) return
      if (receipt.jobId !== job || receipt.action !== 'verify' || !validId(receipt.runId)
          || (run ? receipt.runId !== run : receipt.phase !== 'running')) {
        result.value = 'unavailable'
        return
      }
      if (receipt.phase === 'running') {
        timer = window.setTimeout(() => void follow(api, receipt.runId), 1000)
        return
      }
      result.value = receipt.errorCode === 'GAME_VERIFY_FILE_MISMATCH' ? 'mismatch' : receipt.phase
      detail.value = receipt.verifiedFiles === null ? gameResultError(receipt, t)
        : t('game.maintenance.filesVerified', { n: receipt.verifiedFiles.toLocaleString() })
    } catch (cause) {
      if (id !== attempt) return
      result.value = 'unavailable'
      detail.value = errorText(cause, '')
    }
  }

  result.value = 'running'
  await follow(bridge)
}
</script>

<template>
  <div v-if="target" class="min-w-0">
    <button type="button" class="btn btn-xs issue-game-verify" :disabled="disabled || result === 'running'" @click="verify">
      {{ t(prefix + 'action') }}
    </button>
    <div role="status" class="text-sm break-words">
      <p v-if="result" :data-game-verify-result="result">
        {{ t(result === 'running' ? 'game.maintenance.verifying' : prefix + (result === 'interrupted' ? 'failed' : result)) }}
        <bdi v-if="detail">{{ detail }}</bdi>
      </p>
    </div>
    <button v-if="canReadInstall && !tools" type="button" class="btn btn-xs issue-game-repair" :disabled="disabled || result === 'running'"
      @click="tools = true">{{ t(prefix + 'openTools') }}</button>
    <template v-if="tools">
      <GameManagedRepair v-if="exactStatus" :key="target.key" :status="exactStatus" :disabled="disabled || busy || result === 'running'"
        :refresh="refresh" :start-launcher="publisherAvailable ? startPublisher : undefined" :launcher-busy="phase !== 'idle'" show-launcher />
      <p v-else-if="reading" role="status">{{ t('game.install.reading') }}</p>
      <p v-else role="status">{{ t(readError || prefix + 'registrationUnavailable') }}</p>
      <button v-if="readError && !reading" class="btn btn-xs" type="button" @click="refresh(target.game)">{{ t('game.common.retry') }}</button>
    </template>
  </div>
</template>
