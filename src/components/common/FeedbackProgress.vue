<script setup lang="ts">
import 'daisyui/components/progress.css'
import type { ProgressContent } from '@/features/feedback/notifications'

const props = defineProps<ProgressContent>()
const emit = defineEmits<{ resize: [] }>()
const root = useTemplateRef('root')
const value = computed(() => typeof props.percent === 'number' && Number.isFinite(props.percent)
  ? Math.min(100, Math.max(0, props.percent)) : undefined)

// 字节数更新不一定改变布局。只在内容尺寸改变时通知外层重排卡片。
let observer: ResizeObserver | undefined
onMounted(() => {
  observer = new ResizeObserver(() => emit('resize'))
  observer.observe(root.value!)
})
onBeforeUnmount(() => observer?.disconnect())
</script>

<template>
  <!-- 外层通知自带 alert；只读出阶段，不用每次变化的字节数打断读屏。 -->
  <div ref="root" aria-live="off">
    <div><span role="status">{{ label }}</span><span v-if="value !== undefined"> · {{ value }}%</span></div>
    <small v-if="detail">{{ detail }}</small>
    <progress v-if="value !== undefined" class="progress" :aria-label="label" :value="value" max="100" />
  </div>
</template>

<style scoped>
small { display: block; color: var(--muted); }
.progress { display: block; margin-top: 0.375rem; color: var(--focus); border-radius: 1rem; }
</style>
