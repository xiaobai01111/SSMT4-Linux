<script setup lang="ts">
import 'daisyui/components/card.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import { handledFailure } from '@/diagnostics/operations'
import GameEditorSection from '@/components/games/profile/GameEditorSection.vue'
import GamePathInput from '@/components/games/GamePathInput.vue'
import type { GameInstallStatus, GamePrefixAction } from '@/desktop/bridge'
import { showNotification } from '@/features/feedback/notifications'
import { gameErrorKey } from '@/features/games/error'

const props = defineProps<{
  gameId?: string, managed?: GameInstallStatus['installed'], importedPrefix?: string, showPicker: boolean, synchronized: boolean,
}>()
const emit = defineEmits<{ receipt: [text: string] }>()
const prefix = defineModel<string>({ required: true })
const t = useUiText()
const bridge = window.ssmt4Desktop?.gameProfiles
const entryInPrefix = computed(() => props.managed?.entryInPrefix === true)
const custom = computed(() => entryInPrefix.value ? '' : prefix.value)
// 外部正文断盘不影响启动器自有的 Prefix；宿主会独立核实 Prefix 路径。
const assigned = computed(() => props.managed?.prefix ?? props.importedPrefix)
const effective = computed(() => custom.value || assigned.value || '')
const managedOffline = computed(() => !custom.value && props.managed?.online === false)
const canOperate = computed(() => !!(bridge && props.gameId && effective.value && props.synchronized && !managedOffline.value))
const canRebuild = computed(() => canOperate.value && !entryInPrefix.value && !custom.value)
const busy = ref(false), confirmation = ref(false), backupPath = ref('')
useFeedbackNotice(() => managedOffline.value ? {
  type: 'warning', title: t('game.prefix.title'), text: t('game.prefix.managedOffline'),
} : undefined)

function notifyFailure(phase: GamePrefixAction | 'copy', cause: unknown, message: string) {
  showNotification('error', t('game.prefix.title'), t(handledFailure('game_prefix', cause, { notice: message, phase, gameId: props.gameId })))
}

// 已保存路径或受管安装状态变化时，旧的确认及操作结果不再适用。
watch([effective, managedOffline, entryInPrefix], () => { confirmation.value = false; backupPath.value = '' })

async function copy() {
  try {
    await navigator.clipboard.writeText(effective.value)
    emit('receipt', 'game.prefix.copied')
  } catch (cause) {
    notifyFailure('copy', cause, 'game.prefix.copyFailed')
  }
}

async function operate(action: GamePrefixAction) {
  if (!bridge || !props.gameId || !canOperate.value || busy.value) return
  confirmation.value = false
  busy.value = true
  backupPath.value = ''
  let failure = 'game.prefix.operationFailed'
  try {
    const reply = await bridge.prefix(action, props.gameId, effective.value)
    if ('error' in reply) {
      failure = gameErrorKey(reply) ?? reply.error
      throw reply
    }
    if (action === 'open-prefix') {
      emit('receipt', 'game.prefix.opened')
    } else {
      backupPath.value = reply.value.path
      showNotification('success', t('game.prefix.title'), t(action === 'backup-prefix' ? 'game.prefix.backedUp' : 'game.prefix.rebuilt'))
    }
  } catch (cause) {
    notifyFailure(action, cause, failure)
  } finally { busy.value = false }
}
</script>

<template>
  <GameEditorSection :title="t('game.prefix.wineTitle')">
    <div class="card card-border prefix-panel">
      <div class="editor-fields">
        <GamePathInput v-if="!entryInPrefix" v-model="prefix" :label="t('game.prefix.customPath')" kind="directory" :show-picker="showPicker" />
        <label class="editor-field">{{ t('game.prefix.managedPath') }}<input class="input input-sm technical" dir="ltr" type="text" :value="assigned" :placeholder="t('game.prefix.pendingAssignment')" readonly /></label>
      </div>
      <div class="prefix-actions">
        <button type="button" class="btn btn-sm" :disabled="!effective || busy" @click="copy">{{ t('game.prefix.copyPath') }}</button>
        <button type="button" class="btn btn-sm" :disabled="!canOperate || busy" @click="operate('open-prefix')">
          <AppIcon name="folder" />{{ t('game.prefix.open') }}
        </button>
        <button type="button" class="btn btn-sm" :disabled="!canOperate || busy" @click="operate('backup-prefix')">{{ t('game.prefix.backup') }}</button>
        <button type="button" class="btn btn-sm btn-ghost rebuild-btn" :disabled="!canRebuild || busy" @click="confirmation = true">{{ t('game.prefix.rebuild') }}</button>
      </div>
      <div v-if="confirmation" class="confirm-box" role="group" :aria-label="t('game.prefix.confirmRebuild')">
        <p>{{ t('game.prefix.rebuildWarning') }}</p>
        <div class="editor-actions">
          <button type="button" class="btn btn-sm" @click="confirmation = false">{{ t('game.common.cancel') }}</button>
          <button type="button" class="btn btn-sm btn-error" :disabled="!canRebuild" @click="operate('rebuild-prefix')">{{ t('game.prefix.confirmRebuild') }}</button>
        </div>
      </div>
      <p v-if="!managedOffline && effective && !synchronized" class="editor-help">{{ t('game.prefix.saveToManage') }}</p>
      <p v-if="entryInPrefix" class="editor-help">{{ t('game.prefix.installedProgram') }}</p>
      <p v-else-if="custom" class="editor-help">{{ t('game.prefix.customHint') }}</p>
      <p v-if="busy" class="editor-help" role="status">{{ t('game.prefix.working') }}</p>
      <bdi v-if="backupPath" class="technical">{{ backupPath }}</bdi>
    </div>
  </GameEditorSection>
</template>

<style scoped>
.prefix-panel {
  display: grid;
  gap: 0.7rem;
  padding: 0.9rem 1rem;
  border-color: var(--book-rule);
  background: var(--tile-bg, var(--book-paper));
}
.prefix-panel > .editor-help { margin: 0; }
.prefix-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.45rem;
  padding-top: 0.65rem;
  border-top: 1px solid var(--book-rule);
}
.prefix-actions .btn svg { inline-size: 0.95rem; block-size: 0.95rem; }
.rebuild-btn { color: var(--color-error); }
.rebuild-btn:hover:not(:disabled) { background: color-mix(in srgb, var(--color-error) 14%, transparent); }
.confirm-box {
  display: grid;
  gap: 0.55rem;
  padding: 0.75rem 0.9rem;
  border: 1px solid color-mix(in srgb, var(--color-warning) 45%, var(--book-rule));
  border-inline-start: 0.25rem solid var(--color-warning);
  border-radius: var(--radius-box);
  background: var(--book-spine);
  font-size: 0.84rem;
}
.confirm-box p { margin: 0; color: var(--book-ink); }
</style>
