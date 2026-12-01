<script setup lang="ts">
import { ElDialog } from 'element-plus/es/components/dialog/index'
import { usePreferencesStore } from '@/stores/preferences'
import english from '../../../locales/onboarding/en.json'
import chinese from '../../../locales/onboarding/zh-CN.json'

// 两个语言包使用同一组文档键；打开后继续响应界面语言。
defineProps<{ title: string, document: keyof typeof english }>()
const emit = defineEmits<{ closed: [] }>()
const preferences = usePreferencesStore()
const localizedDocuments = { en: english, 'zh-CN': chinese }
</script>

<template>
  <!-- 关闭动画结束再卸载，让 Element Plus 把焦点交还给原按钮。 -->
  <ElDialog :model-value="true" :title="title" class="onboarding-document" append-to-body align-center
    width="min(48rem, 91vw)" :lock-scroll="false" @closed="emit('closed')">
    <section v-for="(section, index) in localizedDocuments[preferences.values.language][document]"
      :key="section.heading" class="document-section">
      <h2>{{ index + 1 }}. {{ section.heading }}</h2>
      <p v-for="paragraph in section.paragraphs" :key="paragraph" class="document-paragraph">{{ paragraph }}</p>
    </section>
    <slot />
  </ElDialog>
</template>

<style>
/* Element Plus 把阅读窗传送到 body；用专用类限制其主题和滚动范围。 */
.el-dialog.onboarding-document {
  --el-dialog-bg-color: var(--surface);
  --el-dialog-border-radius: 0.625rem;
  --el-text-color-primary: var(--text);
  --el-text-color-regular: var(--text);
  display: flex;
  flex-direction: column;
  max-block-size: 78dvh;
  overflow: hidden;
  border: 1px solid var(--surface-border);
}
.onboarding-document .el-dialog__body { min-block-size: 0; overflow: auto; line-height: 1.65; }
.onboarding-document .el-dialog__header { flex: none; }
</style>

<style scoped>
.document-section + .document-section { margin-block-start: 1.5rem; }
.document-section h2 { margin: 0 0 0.5rem; font-size: 1rem; }
.document-paragraph { margin: 0 0 1em; overflow-wrap: anywhere; }
.document-paragraph:last-child { margin-block-end: 0; }
</style>
