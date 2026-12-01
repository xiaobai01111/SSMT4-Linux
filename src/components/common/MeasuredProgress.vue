<script setup lang="ts">
import 'daisyui/components/progress.css'

// 原生进度条保留实际单位；可访问描述使用与画面一致的本地化计数。
defineProps<{ label: string, value: number, total: number, valueText: string }>()
</script>

<template>
  <div class="grid gap-1">
    <span>{{ valueText }}</span>
    <progress class="progress w-full" :aria-label="label" :aria-valuetext="valueText" :value="value" :max="total" />
  </div>
</template>
