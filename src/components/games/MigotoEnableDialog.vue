<script setup lang="ts">
import 'daisyui/components/button.css'
import 'daisyui/components/modal.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import MigotoCheckReport from './MigotoCheckReport.vue'
import MigotoModePicker from './MigotoModePicker.vue'
import { loaderFor, statusFor, type MigotoMode } from '@/features/games/launch'
import { isMigotoModeAvailable } from '@/features/games/migoto'
import type { GameProfile } from '@/features/games/profile'
import { loaderLabel } from '@/features/mods/managers'
import type { MigotoSnapshot } from '@/features/mods/migoto'

const props = defineProps<{ gameId: string, profile: GameProfile, importer: MigotoSnapshot['importers'][number], targetMode?: MigotoMode }>()
const emit = defineEmits<{ confirm: [mode: MigotoMode], closed: [] }>()
const id = useId()
const t = useUiText()
const dialog = useTemplateRef<HTMLDialogElement>('dialog')
const mode = ref(props.targetMode ?? props.profile.launch.migotoMode)
// 加载器页面只检查目标模式，普通游戏设置可以在所有受支持的版本间选择。
const choices = computed(() => props.targetMode ? [props.targetMode] : undefined)
const fixedMode = computed(() => !!props.targetMode || (loaderFor(mode.value).protocol === 'importer'
  && Boolean(props.importer.dx12Status) && props.importer.capabilities?.length === 1))
const switching = computed(() => props.profile.launch.migotoEnabled && props.profile.launch.migotoMode !== mode.value)
const open = ref(false)
const modeAvailable = computed(() => isMigotoModeAvailable(mode.value, props.importer))
const { available, result, failure, pending, check } = useMigotoCheck(() => {
  const { profile, gameId, importer } = props
  if (!open.value || !modeAvailable.value) return
  return { gameId, importer, profile: { ...profile, launch: { ...profile.launch, migotoEnabled: true, migotoMode: mode.value } } }
}, true)

function dismiss() {
  open.value = false
  dialog.value?.close()
  emit('closed')
}

function confirm() {
  if (!result.value?.ready || !dialog.value?.open) return
  const selected = mode.value
  dismiss()
  emit('confirm', selected)
}

onMounted(() => {
  dialog.value?.showModal()
  open.value = true
})
onBeforeUnmount(() => dialog.value?.close())
</script>

<template>
  <dialog :id="id" ref="dialog" class="modal migoto-enable" :aria-labelledby="`${id}-title`"
    :aria-describedby="`${id}-hint`" @cancel.prevent="dismiss">
    <div class="modal-box enable-box">
      <header class="enable-header">
        <span class="enable-icon"><AppIcon name="layers" /></span>
        <h2 :id="`${id}-title`">{{ t(switching ? 'migoto.manager.switchTitle' : 'game.launch.migotoEnabled') }}</h2>
        <button type="button" class="btn btn-sm btn-ghost btn-square" :aria-label="t('game.common.close')"
          :title="t('game.common.close')" @click="dismiss"><AppIcon name="close" /></button>
      </header>
      <div class="enable-scroll">
        <p :id="`${id}-hint`" class="enable-hint" :class="{ 'switch-warning': switching }">
          {{ switching ? t('migoto.manager.switchConfirm', {
            game: importer.gameName ?? gameId, from: loaderLabel(profile.launch.migotoMode, importer), to: loaderLabel(mode, importer),
          }) : t(fixedMode ? 'migoto.mode.enableSingleHint' : 'migoto.mode.enableHint') }}
        </p>
        <div class="enable-flow">
          <section class="enable-modes" :aria-labelledby="`${id}-modes`">
            <MigotoModePicker v-model="mode" class="enable-picker" :importer="importer" :fixed="fixedMode"
              :choices="choices" :selected-hints="!!choices" />
            <p v-if="!targetMode && importer.vulkan" class="enable-hint vulkan-note">
              {{ t(statusFor(importer.vulkan.importer).hint, { version: importer.vulkan.version }) }}
            </p>
          </section>
          <section class="enable-checks" :aria-labelledby="`${id}-checks`">
            <h3 :id="`${id}-checks`">{{ t('settings.dependencies.title') }}</h3>
            <p v-if="available && !modeAvailable" class="enable-hint">{{ t('migoto.check.selectMode') }}</p>
            <MigotoCheckReport v-else :available="available" :result="result" :failure="failure" :pending="pending" />
          </section>
        </div>
      </div>
      <form method="dialog" class="modal-action enable-actions" @submit.prevent="confirm">
        <button type="button" class="btn btn-sm btn-ghost enable-cancel" @click="dismiss">{{ t('game.common.cancel') }}</button>
        <button v-if="available && !pending && (failure || result && !result.ready)" type="button" class="btn btn-sm btn-outline" @click="check">
          <AppIcon name="refresh" />
          {{ t('migoto.check.recheck') }}
        </button>
        <button type="submit" class="btn btn-sm btn-primary enable-confirm" :disabled="!result?.ready">{{ t(switching ? 'migoto.manager.switch' : 'migoto.mode.enable') }}</button>
      </form>
    </div>
  </dialog>
</template>

<style scoped>
.migoto-enable {
  --enable-accent: var(--color-info, var(--focus));
  --enable-muted: var(--appearance-muted, var(--book-muted, var(--muted)));
  --enable-border: var(--color-base-300, var(--surface-border));
  --enable-inset: clamp(0.875rem, 3vw, 1.5rem);
  border: 0;
}

.migoto-enable[open] {
  background: light-dark(#171d3270, #080b12aa);
  backdrop-filter: blur(3px);
}

.enable-box {
  display: flex;
  flex-direction: column;
  width: min(56rem, calc(100% - 1.5rem));
  max-width: none;
  max-height: calc(100dvh - 1.5rem);
  padding: 0;
  overflow: hidden;
  border: 1px solid var(--enable-border);
  border-radius: 0.875rem;
  background: var(--color-base-100, var(--surface));
  box-shadow: 0 1.5rem 4.5rem #080b1259;
  color: var(--color-base-content, var(--text));
}

.enable-header {
  display: grid;
  grid-template-columns: auto minmax(0, 1fr) auto;
  align-items: center;
  flex: none;
  gap: 0.75rem;
  padding: 0.875rem var(--enable-inset);
  border-block-end: 1px solid var(--enable-border);
  background: linear-gradient(105deg, color-mix(in srgb, var(--enable-accent) 9%, transparent), transparent 65%);
}

.enable-header h2 {
  margin: 0;
  font-size: clamp(1.0625rem, 2.4vw, 1.375rem);
  line-height: 1.3;
}

.enable-icon {
  display: grid;
  inline-size: 2.375rem;
  aspect-ratio: 1;
  place-items: center;
  border: 1px solid color-mix(in srgb, var(--enable-accent) 26%, transparent);
  border-radius: 0.5rem;
  background: color-mix(in srgb, var(--enable-accent) 12%, transparent);
  color: var(--enable-accent);
}

.enable-icon svg { inline-size: 1.25rem; }
.enable-box .btn svg { inline-size: 1rem; block-size: 1rem; flex: none; }

/* 短窗口只滚动正文，导入器切换时仍可看到确认操作。 */
.enable-scroll {
  min-block-size: 0;
  padding: 1.125rem var(--enable-inset);
  overflow: auto;
  overscroll-behavior: contain;
  scrollbar-width: thin;
  overflow-wrap: anywhere;
}

.enable-hint {
  margin: 0;
  color: var(--enable-muted);
  font-size: 0.875rem;
}

.switch-warning {
  color: var(--text);
  font-weight: 600;
  line-height: 1.6;
}

.enable-flow {
  display: grid;
  gap: 1.5rem;
  margin-block-start: 1.25rem;
}

/* 每个分区自带标题，标题与上方内容之间需要明确的分组间距。 */
.enable-modes,
.enable-checks {
  display: grid;
  gap: 0.625rem;
  min-inline-size: 0;
}

.enable-picker {
  grid-template-columns: minmax(0, 1fr);
  gap: 0;
  min-inline-size: 0;
  margin: 0;
  padding: 0;
  border: 0;
  font-size: 0.875rem;
}

.enable-picker :deep(legend),
.enable-checks h3 {
  margin: 0;
  padding: 0;
  color: inherit;
  font-size: 0.9375rem;
  font-weight: 650;
}

/* 导入器选项横向排成一行；窄窗口由网格自动折行，不退化成竖排列表。 */
.enable-picker :deep(label) {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  min-block-size: 2.75rem;
  padding: 0.5rem 0.75rem;
  border: 1px solid var(--enable-border);
  border-radius: var(--radius-field);
  background: var(--color-base-100);
  font-weight: 550;
  cursor: pointer;
}

.enable-picker :deep(label:has(:enabled):hover) {
  background: var(--color-base-200);
}

/* 选中项用左侧强调条和淡底色表示，与依赖检查的状态色同一套语言。 */
.enable-picker :deep(label:has(:enabled:checked)) {
  border-color: color-mix(in srgb, var(--enable-accent) 55%, var(--enable-border));
  background: color-mix(in srgb, var(--enable-accent) 10%, var(--color-base-100));
  box-shadow: inset 2px 0 0 var(--enable-accent);
}

.enable-picker :deep(input) { margin: 0; }
.enable-picker :deep(input:checked) { color: var(--enable-accent); }
.enable-picker :deep(input:disabled) {
  border-color: currentColor;
  opacity: 0.55;
}

/* 不可用的导入器仍在同一行内，只降低文字对比度。 */
.enable-picker :deep(label:has(:disabled)) {
  color: var(--enable-muted);
  cursor: default;
}

.enable-picker :deep(p),
.vulkan-note {
  margin: 0;
  padding: 0.5rem 0.125rem 0;
  color: var(--enable-muted);
  font-size: 0.8125rem;
  line-height: 1.55;
}

/* 固定模式下只显示当前导入器名称：作为说明文字，不套选项边框。 */
.enable-picker :deep(p:not([id])) {
  padding: 0.5rem 0.75rem;
  border: 1px solid var(--enable-border);
  border-radius: var(--radius-field);
  background: var(--color-base-100);
  color: inherit;
  font-size: 0.9375rem;
  font-weight: 600;
}

.vulkan-note { margin-block-start: 0.5rem; }

/* 依赖检查按可用宽度自动分列：项数少时一列，项数多时两列，
   避免十几项检查把对话框撑到满屏高度。列数由 auto-fit 决定，不写死。 */
.enable-checks :deep(.check-list) {
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 20rem), 1fr));
  gap: 0.5rem;
  margin-block-start: 0;
}

.enable-checks :deep(.check-item) {
  padding: 0.5rem 0.75rem;
  border: 1px solid var(--enable-border);
  border-radius: var(--radius-field);
  background: var(--color-base-100);
}

/* 未通过项用左侧警告条和淡底色标出，不改变卡片尺寸。 */
.enable-checks :deep(.check-item[data-status="missing"]) {
  border-color: color-mix(in srgb, var(--color-warning) 45%, var(--enable-border));
  background: color-mix(in srgb, var(--color-warning) 8%, var(--color-base-100));
  box-shadow: inset 2px 0 0 var(--color-warning);
}

/* 检查项里的可执行文件路径只在分隔符处换行，不把版本号拆到两行。 */
.enable-checks :deep(.check-detail) {
  overflow-wrap: normal;
  word-break: normal;
}

/* 选项足够宽时并排一行；空间不足时按最小可读宽度自动折行。 */
@media (min-width: 40rem) {
  .enable-picker {
    grid-template-columns: repeat(auto-fit, minmax(13.5rem, 1fr));
    gap: 0.5rem;
  }

  .enable-picker :deep(label) {
    white-space: nowrap;
  }

  .enable-picker :deep(p),
  .enable-picker :deep(legend) {
    grid-column: 1 / -1;
  }

  .enable-picker :deep(p) {
    padding-block-start: 0;
  }
}

.enable-actions {
  flex: none;
  flex-wrap: wrap;
  margin: 0;
  padding: 0.75rem var(--enable-inset);
  border-block-start: 1px solid var(--enable-border);
  background: var(--color-base-200);
}

.enable-actions .btn { max-inline-size: 100%; }
.enable-cancel { margin-inline-end: auto; }
.enable-confirm { min-inline-size: 4.25rem; }


</style>
