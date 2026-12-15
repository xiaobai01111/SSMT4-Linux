<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/collapse.css'
import 'daisyui/components/input.css'
import 'daisyui/components/select.css'
import 'daisyui/components/toggle.css'
import 'daisyui/utilities/join.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { MigotoOptions } from '@/features/mods/migoto'

const props = defineProps<{ draft: MigotoOptions }>()

const t = useUiText()
const id = useId()

const methods = ['direct', 'shell'] as const
const priorities = ['idle', 'belowNormal', 'normal', 'aboveNormal', 'high'] as const
const advancedKeys = ['forceRendering', 'silentWarnings', 'hunting', 'exportShaders', 'callLogging', 'debugLogging'] as const
const advancedTotal = advancedKeys.length
const maxDelay = 0x7fffffff
const maxTimeout = Math.floor(maxDelay / 1000)

function clampTimeout(value: number) {
  return Math.min(maxTimeout, Math.max(1, Math.round(value) || 1))
}

function clampDelay(value: number) {
  return Math.min(maxDelay, Math.max(0, Math.round(value) || 0))
}

const enabledCount = computed(() => advancedKeys.filter(key => props.draft[key]).length)
const delayDisplay = computed(() => clampDelay(Number(props.draft.delay)))
// 折叠栏与管理页共用规范化后的草稿摘要，输入越界时也与保存值一致。
const launchSummary = computed(() => t('migoto.panel.launchSummary', {
  method: t(`migoto.bridge.method.${props.draft.method}`),
  delay: t('migoto.bridge.delayValue', { n: delayDisplay.value }),
}))
defineExpose({ launchSummary })

const timeoutDisplay = computed(() => clampTimeout(Number(props.draft.timeout)))

function setDelay() {
  props.draft.delay = delayDisplay.value
}

function setTimeoutSeconds(value: number) {
  props.draft.timeout = clampTimeout(value)
}
</script>

<template>
  <details open class="collapse collapse-arrow disclosure advanced-section">
    <summary class="collapse-title advanced-summary">
      <span class="advanced-summary__title">
        <AppIcon name="settings" class="section-icon" />
        <span>{{ t('migoto.advanced.title') }}</span>
      </span>
      <span class="advanced-summary__meta">
        <span class="badge badge-sm badge-ghost tabular-nums">
          {{ launchSummary }}
        </span>
        <span class="badge badge-sm tabular-nums" :class="enabledCount ? 'badge-soft badge-info' : 'badge-ghost'">
          {{ t('migoto.advanced.enabledCount', { count: enabledCount, total: advancedTotal }) }}
        </span>
      </span>
    </summary>

    <div class="collapse-content advanced-content">
      <div class="advanced-group">
        <h4 class="group-heading">{{ t('migoto.workspace.advancedRuntimeGroup') }}</h4>
        <div class="runtime-grid">
          <div class="field-item">
            <label class="field-label" :for="`${id}-bridge-method`">{{ t('migoto.bridge.method') }}</label>
            <select :id="`${id}-bridge-method`" v-model="draft.method" class="select select-sm">
              <option v-for="method in methods" :key="method" :value="method">{{ t(`migoto.bridge.method.${method}`) }}</option>
            </select>
          </div>

          <div class="field-item">
            <label class="field-label" :for="`${id}-bridge-priority`">{{ t('migoto.bridge.priority') }}</label>
            <select :id="`${id}-bridge-priority`" v-model="draft.priority" class="select select-sm">
              <option v-for="priority in priorities" :key="priority" :value="priority">{{ t(`migoto.bridge.priority.${priority}`) }}</option>
            </select>
          </div>

          <div class="field-item">
            <div class="field-head">
              <label class="field-label" :for="`${id}-bridge-delay`">{{ t('migoto.bridge.delay') }}</label>
              <span class="badge badge-xs badge-ghost tabular-nums">{{ t('migoto.bridge.delayValue', { n: delayDisplay }) }}</span>
            </div>
            <input
              :id="`${id}-bridge-delay`"
              v-model.number="draft.delay"
              class="input input-sm tabular-nums"
              type="number"
              min="0"
              :max="maxDelay"
              @change="setDelay"
            />
          </div>
        </div>

        <div class="timeout-row">
          <div class="timeout-row__info">
            <div class="timeout-row__title">
              <label class="field-label" :for="`${id}-timeout`">{{ t('migoto.advanced.timeout') }}</label>
              <span class="badge badge-xs badge-ghost tabular-nums">{{ t('migoto.advanced.secondsValue', { n: timeoutDisplay }) }}</span>
            </div>
            <p :id="`${id}-timeout-hint`" class="field-hint">{{ t('migoto.advanced.timeoutHint') }}</p>
          </div>
          <div class="join timeout-join">
            <button
              type="button"
              class="btn btn-sm btn-square join-item"
              :aria-label="t('migoto.advanced.timeoutDecrease')"
              :disabled="timeoutDisplay <= 1"
              @click="setTimeoutSeconds(timeoutDisplay - 1)"
            >−</button>
            <input
              :id="`${id}-timeout`"
              v-model.number="draft.timeout"
              class="input input-sm join-item tabular-nums"
              type="number"
              min="1"
              :max="maxTimeout"
              :aria-describedby="`${id}-timeout-hint`"
              @change="setTimeoutSeconds(Number(draft.timeout))"
            />
            <button
              type="button"
              class="btn btn-sm btn-square join-item"
              :aria-label="t('migoto.advanced.timeoutIncrease')"
              :disabled="timeoutDisplay >= maxTimeout"
              @click="setTimeoutSeconds(timeoutDisplay + 1)"
            >+</button>
          </div>
        </div>
      </div>

      <div class="advanced-group">
        <h4 class="group-heading">{{ t('migoto.workspace.advancedDebugGroup') }}</h4>
        <div class="switch-grid">
          <div v-for="key in advancedKeys" :key="key" class="switch-tile" :class="{ 'switch-tile--active': draft[key] }">
            <div class="switch-tile__head">
              <label :for="`${id}-${key}`">{{ t(`migoto.advanced.${key}`) }}</label>
              <input
                :id="`${id}-${key}`"
                v-model="draft[key]"
                type="checkbox"
                role="switch"
                class="toggle toggle-sm toggle-primary"
                :aria-describedby="`${id}-${key}-hint`"
              />
            </div>
            <p :id="`${id}-${key}-hint`" class="switch-tile__hint">{{ t(`migoto.advanced.${key}Hint`) }}</p>
          </div>
        </div>
      </div>
    </div>
  </details>
</template>

<style scoped>
.advanced-section {
  min-inline-size: 0;
  border: 1px solid var(--appearance-border);
  border-radius: 0.75rem;
  background: var(--appearance-card);
}

.advanced-summary {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem 0.75rem;
  min-block-size: 3rem;
  padding: 0.65rem 2.5rem 0.65rem var(--group-inset);
  font-size: 0.9375rem;
  font-weight: 650;
  cursor: pointer;
}

.advanced-summary__title,
.advanced-summary__meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.45rem;
  min-inline-size: 0;
}

.section-icon {
  inline-size: 1rem;
  block-size: 1rem;
  flex-shrink: 0;
  color: var(--appearance-muted);
}

.advanced-content {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 1rem;
  padding: 0.875rem var(--group-inset) 1rem;
  border-block-start: 1px solid var(--appearance-border);
}

.advanced-group {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.625rem;
  min-inline-size: 0;
}

.group-heading {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.8125rem;
  font-weight: 650;
}

.runtime-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 0.625rem 0.875rem;
  min-inline-size: 0;
}

.field-item {
  display: grid;
  gap: 0.3rem;
  align-content: start;
  min-inline-size: 0;
}

.field-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.375rem;
}

.field-label {
  color: var(--text);
  font-size: 0.8125rem;
  font-weight: 600;
}

.field-hint {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.78125rem;
  line-height: 1.45;
}

.timeout-row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.625rem 1rem;
  padding: 0.625rem 0.75rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
}

.timeout-row__info {
  display: grid;
  gap: 0.2rem;
  min-inline-size: 0;
}

.timeout-row__title {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.45rem;
}

.timeout-join {
  flex-shrink: 0;
}

.timeout-join input {
  inline-size: 4.75rem;
  text-align: center;
  appearance: textfield;
}

.timeout-join input::-webkit-inner-spin-button {
  appearance: none;
}

.switch-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 0.625rem;
  min-inline-size: 0;
}

.switch-tile {
  display: grid;
  gap: 0.3rem;
  align-content: start;
  min-inline-size: 0;
  padding: 0.65rem 0.75rem;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  transition: border-color 140ms ease, background-color 140ms ease;
}

.switch-tile--active {
  border-color: color-mix(in srgb, var(--appearance-accent) 45%, var(--appearance-border));
  background: color-mix(in srgb, var(--appearance-accent) 7%, var(--color-base-200));
}

.switch-tile__head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
}

.switch-tile__head label {
  font-size: 0.8125rem;
  font-weight: 600;
  cursor: pointer;
}

.switch-tile__hint {
  margin: 0;
  color: var(--appearance-muted);
  font-size: 0.75rem;
  line-height: 1.4;
}

.tabular-nums {
  font-variant-numeric: tabular-nums;
}

.badge {
  white-space: nowrap;
}

@container (max-width: 52rem) {
  .runtime-grid,
  .switch-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

@container (max-width: 32rem) {
  .runtime-grid,
  .switch-grid {
    grid-template-columns: minmax(0, 1fr);
  }
}

@media (prefers-reduced-motion: reduce) {
  .switch-tile {
    transition: none;
  }
}
</style>
