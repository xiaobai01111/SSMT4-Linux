<script setup lang="ts">
const t = useUiText()
const { state } = useNavigationProgress()

const barStyle = computed(() => ({
  transform: `scaleX(${Math.min(100, Math.max(0, state.value.progress)) / 100})`,
}))
</script>

<template>
  <div
    class="route-progress"
    :class="{
      'route-progress--visible': state.visible,
      'route-progress--finishing': state.finishing,
    }"
    :role="state.visible ? 'progressbar' : undefined"
    :aria-label="state.visible ? t('app.navigation.loading') : undefined"
    :aria-valuemin="state.visible ? 0 : undefined"
    :aria-valuemax="state.visible ? 100 : undefined"
    :aria-valuenow="state.visible ? Math.round(state.progress) : undefined"
    :aria-hidden="!state.visible || undefined"
  >
    <span class="route-progress__bar" :style="barStyle" />
  </div>
</template>

<style scoped>
.route-progress {
  position: absolute;
  z-index: 20;
  inset-block-start: var(--titlebar-height);
  inset-inline: 0;
  block-size: 2.5px;
  overflow: hidden;
  opacity: 0;
  pointer-events: none;
  transition: opacity 160ms ease;
}

.route-progress--visible {
  opacity: 1;
}

.route-progress--finishing {
  opacity: 0;
  transition: opacity 220ms ease;
}

.route-progress__bar {
  display: block;
  inline-size: 100%;
  block-size: 100%;
  transform-origin: left center;
  background: linear-gradient(90deg, var(--focus), light-dark(#0864ac, #459fff));
  box-shadow: 0 0 8px color-mix(in srgb, light-dark(#0864ac, #459fff) 45%, transparent);
  transition: transform 180ms cubic-bezier(0.22, 1, 0.36, 1);
  will-change: transform;
}

@media (prefers-reduced-motion: reduce) {
  .route-progress,
  .route-progress--finishing,
  .route-progress__bar {
    transition: none;
  }
}
</style>
