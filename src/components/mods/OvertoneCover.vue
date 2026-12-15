<script setup lang="ts">
import AppIcon from '@/components/icons/AppIcon.vue'
import type { OvertoneMod } from '@/features/mods/migoto'

const props = defineProps<{ entry: OvertoneMod, load: (id: string) => Promise<string | undefined> }>()
const emit = defineEmits<{ preview: [image: string] }>()
const t = useUiText()
const button = useTemplateRef<HTMLButtonElement>('button')
const image = ref('')
let observer: IntersectionObserver | undefined
let ticket = 0

// 宿主返回的是整张位图。滚动出可视区域就释放引用，不能长期保存整个库的图片。
async function visible(inside: boolean) {
  const current = ++ticket
  if (!inside) {
    image.value = ''
    return
  }
  try {
    const source = await props.load(props.entry.id)
    if (ticket === current && source) image.value = source
  } catch {
    // 封面损坏不影响 Mod 操作。保留手动预览入口，让用户可以重试并查看错误。
    if (ticket === current) image.value = ''
  }
}

onMounted(() => {
  if (!button.value || !window.IntersectionObserver) return
  observer = new IntersectionObserver(entries => {
    const last = entries.at(-1)
    if (last) void visible(last.isIntersecting)
  })
  observer.observe(button.value)
})

onBeforeUnmount(() => {
  ticket++
  observer?.disconnect()
})
</script>

<template>
  <button v-if="entry.hasCover" ref="button" class="btn btn-ghost btn-square cover" type="button" aria-haspopup="dialog"
    :aria-label="t('mods.overtone.coverTitle', { name: entry.name })" :title="t('mods.overtone.cover')" @click="emit('preview', image)">
    <img v-if="image" :src="image" alt="" width="40" height="40" decoding="async" @error="image = ''" />
    <AppIcon v-else name="search" />
  </button>
  <span v-else class="cover" aria-hidden="true"><AppIcon name="box" /></span>
</template>

<style scoped>
.cover {
  display: grid;
  place-items: center;
  inline-size: 2.5rem;
  block-size: 2.5rem;
  padding: 0;
  border: 1px solid var(--appearance-border);
  border-radius: var(--radius-field);
  background: var(--color-base-200);
  color: var(--appearance-muted);
  overflow: hidden;
}

.cover svg { inline-size: 1.125rem; block-size: 1.125rem; }
.cover img { inline-size: 100%; block-size: 100%; object-fit: cover; }
</style>
