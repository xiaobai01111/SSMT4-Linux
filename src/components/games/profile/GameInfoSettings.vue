<script setup lang="ts">
import GameEditorSection from '@/components/games/profile/GameEditorSection.vue'
import GamePathInput from '@/components/games/GamePathInput.vue'
import type { GameResource } from '@/desktop/bridge'
import { mediaSource, type GameInfo } from '@/features/games/info'

const t = useUiText()
const props = defineProps<{ game?: GameResource, installLabel: string, installText: string, launcherStatus?: string }>()
const info = defineModel<GameInfo>({ required: true })
const registeredBackground = useGameArtwork(() => props.game, 'background')
// 游戏库没有独立封面时使用当前背景图片；视频不能作为静态封面。
const coverDefault = computed(() => (info.value.backgroundType === 'image' && info.value.image) || props.game?.backgroundPath)
const failed = ref(false)
const path = computed(() => info.value[info.value.backgroundType])
const source = computed(() => path.value ? mediaSource(path.value) : registeredBackground.value)
const previewVideo = computed(() => info.value.backgroundType === 'video' && Boolean(info.value.video))
// 即使两种媒体共用一个地址，切换类型也要用对应的解码器重新尝试。
watch([source, () => info.value.backgroundType], () => { failed.value = false })
const editingPath = ref(false)
const previewErrorId = useId()
const previewError = computed(() => {
  if (editingPath.value || source.value === null || (!path.value && !props.game?.backgroundPath)) return ''
  if (path.value && !source.value) return 'game.info.invalidPath'
  return failed.value || !source.value ? 'game.info.mediaFailed' : ''
})
const invalidPath = computed(() => !!(path.value && previewError.value))
useFeedbackNotice(() => previewError.value ? {
  type: 'error', title: t('game.info.preview'), text: t(previewError.value),
  persistent: invalidPath.value, id: invalidPath.value ? previewErrorId : undefined,
} : undefined)

// 登记背景是图片；从视频恢复后也切回对应的路径栏和预览。
function restoreBackground() {
  // 只移除自定义来源，保留用户对布局和视频播放方式的偏好。
  info.value.backgroundType = 'image'
  info.value.image = ''
  info.value.video = ''
}
</script>

<template>
<div>
  <GameEditorSection :title="t('game.info.basic')">
    <div class="editor-fields">
      <div class="editor-field"><label for="draft-config-name">{{ t('game.info.configName') }}</label>
        <input id="draft-config-name" v-model="info.configName" class="input input-sm technical" aria-describedby="config-name-purpose" />
        <small id="config-name-purpose" class="editor-help">{{ t('game.info.configNameHint') }}</small>
      </div>
      <label class="editor-field">{{ t('game.info.displayName') }}<input v-model="info.displayName" class="input input-sm" /></label>
      <div class="editor-field"><span>{{ t(installLabel) }}</span><bdi class="technical">{{ installText }}</bdi></div>
      <div v-if="launcherStatus" class="editor-field"><span>{{ t('game.import.launcher') }}</span><bdi>{{ launcherStatus }}</bdi></div>
    </div>
  </GameEditorSection>
  <GameEditorSection :title="t('game.info.artwork')">
    <div class="editor-fields">
      <GamePathInput v-model="info.icon" :default-path="game?.iconPath" :label="t('game.info.iconPath')" />
      <div class="editor-actions"><button type="button" class="btn btn-sm" :disabled="!info.icon" @click="info.icon = ''">{{ t('game.info.resetIcon') }}</button></div>
      <p class="editor-help editor-wide">{{ t('game.info.iconHint') }}</p>
      <GamePathInput v-model="info.cover" :default-path="coverDefault" :label="t('game.info.coverPath')" />
      <div class="editor-actions"><button type="button" class="btn btn-sm" :disabled="!info.cover" @click="info.cover = ''">{{ t('game.info.resetCover') }}</button></div>
      <p v-if="!info.cover && coverDefault" class="editor-help editor-wide">{{ t('game.info.coverUsesBackground') }}</p>
    </div>
  </GameEditorSection>
  <GameEditorSection :title="t('game.info.background')">
    <div class="editor-fields">
      <label class="editor-field">{{ t('game.info.backgroundType') }}
        <select v-model="info.backgroundType" class="select select-sm">
          <option value="image">{{ t('game.info.image') }}</option><option value="video">{{ t('game.info.video') }}</option>
        </select>
      </label>
      <label class="editor-field">{{ t('game.info.fit') }}
        <select v-model="info.fit" class="select select-sm">
          <option value="cover">{{ t('game.info.cover') }}</option><option value="contain">{{ t('game.info.contain') }}</option>
          <option value="fill">{{ t('game.info.fill') }}</option>
        </select>
      </label>
      <GamePathInput v-if="info.backgroundType === 'image'" v-model="info.image" :default-path="game?.backgroundPath" class="editor-wide"
        :label="t('game.info.imagePath')" :invalid="invalidPath" :described-by="invalidPath ? previewErrorId : undefined"
        @focusin="editingPath = true" @focusout="editingPath = false" />
      <template v-else>
        <GamePathInput v-model="info.video" kind="file" class="editor-wide" :label="t('game.info.videoPath')"
          :invalid="invalidPath" :described-by="invalidPath ? previewErrorId : undefined"
          @focusin="editingPath = true" @focusout="editingPath = false" />
        <label class="editor-check"><input v-model="info.loop" type="checkbox" class="checkbox checkbox-sm" />{{ t('game.info.loop') }}</label>
        <label class="editor-check"><input v-model="info.muted" type="checkbox" class="checkbox checkbox-sm" />{{ t('game.info.mute') }}</label>
      </template>
      <p class="editor-help editor-wide">{{ t('game.info.backgroundHint') }}</p>
      <figure :key="source ?? undefined" class="background-preview editor-wide">
        <figcaption>{{ t('game.info.preview') }}</figcaption>
        <p v-if="source === null" class="editor-help" role="status">{{ t('game.common.loading') }}</p>
        <p v-else-if="!path && !game?.backgroundPath" class="editor-help" role="status">{{ t('game.info.emptyBackground') }}</p>
        <template v-else-if="source && !failed">
          <img v-if="!previewVideo" :src="source" :alt="t('game.info.preview')" :style="{ objectFit: info.fit }" @error="failed = true" />
          <video v-else :src="source" :aria-label="t('game.info.preview')" :style="{ objectFit: info.fit }" :loop="info.loop" :muted="info.muted" controls playsinline preload="metadata" @error="failed = true" />
        </template>
      </figure>
      <div class="editor-actions editor-wide"><button type="button" class="btn btn-sm" :disabled="info.backgroundType === 'image' && !info.image && !info.video" @click="restoreBackground">{{ t('game.info.resetBackground') }}</button></div>
    </div>
  </GameEditorSection>
</div>
</template>

<style scoped>
.background-preview { display: grid; gap: .5rem; margin: 0; }
.background-preview img, .background-preview video { display: block; width: 100%; aspect-ratio: 16 / 9; border-radius: var(--radius-field); background: #15171a; }
</style>
