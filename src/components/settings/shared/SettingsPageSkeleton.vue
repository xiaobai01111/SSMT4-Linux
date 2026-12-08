<script setup lang="ts">
import { computed, onScopeDispose, ref } from 'vue'
import 'daisyui/components/skeleton.css'

const INLINE_DELAY_MS = 150

const props = withDefaults(defineProps<{ inline?: boolean, rows?: number, delay?: number }>(), {
  inline: false,
  rows: 3,
  delay: undefined,
})
const t = useUiText()
const rowList = computed(() => Array.from({ length: Math.max(1, props.rows) }, (_, index) => index))

// 内联骨架默认延迟 150ms 显示，避免本地 30–80ms 快速 IPC 闪现几帧灰色占位条。
const waitMs = props.delay ?? (props.inline ? INLINE_DELAY_MS : 0)
const visible = ref(waitMs <= 0)
if (waitMs > 0) {
  const timer = setTimeout(() => { visible.value = true }, waitMs)
  onScopeDispose(() => clearTimeout(timer))
}
</script>

<template>
  <div
    v-if="visible"
    class="settings-skeleton"
    :class="{ 'settings-skeleton--inline': inline }"
    :role="inline ? undefined : 'status'"
    :aria-busy="!inline || undefined"
    :aria-hidden="inline || undefined"
  >
    <span v-if="!inline" class="sr-only">{{ t('app.navigation.loading') }}</span>

    <header v-if="!inline" class="settings-skeleton__header" aria-hidden="true">
      <div class="skeleton settings-skeleton__title" />
      <div class="skeleton settings-skeleton__subtitle" />
    </header>

    <div class="settings-skeleton__cards" aria-hidden="true">
      <div v-for="index in rowList" :key="index" class="settings-skeleton__card">
        <div class="skeleton settings-skeleton__heading" />
        <div class="skeleton settings-skeleton__line" />
        <div class="skeleton settings-skeleton__line settings-skeleton__line--short" />
      </div>
    </div>
  </div>
</template>

<style scoped>
.settings-skeleton {
  --appearance-card: light-dark(#fff, #1a1c1e);
  --appearance-border: light-dark(#d6d9de, #303235);
  --color-base-300: light-dark(#dfe3ea, #2a2e35);
  display: flex;
  flex-direction: column;
  gap: 1rem;
  min-block-size: 100%;
  padding: clamp(0.875rem, 2vw, 2rem);
  border: 1px solid light-dark(#dfe2e8, #25272b);
  border-radius: 0.875rem;
  background: light-dark(#f6f7f9, #14171a);
  animation: skeleton-fade-in 140ms ease-out;
}

.settings-skeleton--inline {
  min-block-size: auto;
  padding: 0;
  border: 0;
  border-radius: 0;
  background: transparent;
}

.settings-skeleton__header {
  display: grid;
  gap: 0.5rem;
  padding-block-end: 0.875rem;
  border-block-end: 1px solid var(--appearance-border);
}

.settings-skeleton__title {
  inline-size: min(14rem, 48%);
  block-size: 1.5rem;
  border-radius: 0.45rem;
}

.settings-skeleton__subtitle {
  inline-size: min(26rem, 78%);
  block-size: 0.9rem;
  border-radius: 0.375rem;
}

.settings-skeleton__cards {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.875rem;
}

.settings-skeleton__card {
  display: grid;
  gap: 0.625rem;
  padding: 1rem clamp(0.75rem, 1.5vw, 1.375rem);
  border: 1px solid var(--appearance-border);
  border-radius: 0.75rem;
  background: var(--appearance-card);
}

.settings-skeleton__heading {
  inline-size: min(12rem, 40%);
  block-size: 1rem;
  border-radius: 0.375rem;
}

.settings-skeleton__line {
  inline-size: 92%;
  block-size: 0.8125rem;
  border-radius: 0.375rem;
}

.settings-skeleton__line--short {
  inline-size: 62%;
}

.sr-only {
  position: absolute;
  inline-size: 1px;
  block-size: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}

@keyframes skeleton-fade-in {
  from {
    opacity: 0;
  }
  to {
    opacity: 1;
  }
}

@media (prefers-reduced-motion: reduce) {
  .settings-skeleton {
    animation: none;
  }
}
</style>
