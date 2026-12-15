<script setup lang="ts">
defineProps<{ path: string }>()
</script>

<template>
  <!-- 只在目录边界增加可选断行点，复制路径时不插入空格或隐藏字符。 -->
  <bdi dir="ltr">
    <template v-for="(part, index) in path.split('/')" :key="index"><template v-if="index">/<wbr></template>{{ part }}</template>
  </bdi>
</template>

<style scoped>
bdi {
  font-family: ui-monospace, monospace;
  white-space: break-spaces;
  overflow-wrap: anywhere;
  user-select: text;
}
</style>
