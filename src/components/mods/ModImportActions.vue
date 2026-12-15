<script setup lang="ts">
import AppIcon from '@/components/icons/AppIcon.vue'

// 两种库的文件选择器不相同，由父组件决定是否允许操作并提交给对应宿主。
defineProps<{ canOpen: boolean, canImport: boolean, folderBlocked?: boolean, folderTitle?: string }>()
const emit = defineEmits<{ open: [], folder: [], archive: [] }>()
const t = useUiText()
</script>

<template>
  <button type="button" class="btn btn-sm btn-square open-folder" :disabled="!canOpen" :aria-label="t('mods.local.openModsFolder')"
    :title="folderTitle || t('mods.local.openModsFolder')" @click="emit('open')"><AppIcon name="folder" /></button>
  <button type="button" class="btn btn-sm" :disabled="!canImport" @click="emit('archive')">
    <AppIcon name="box" />{{ t('mods.local.importArchive') }}
  </button>
  <button type="button" class="btn btn-sm btn-primary" :disabled="!canImport || folderBlocked" @click="emit('folder')">
    <AppIcon name="plus" />{{ t('mods.local.importMod') }}
  </button>
</template>
