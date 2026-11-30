<script setup lang="ts">
import type { GameResource } from '@/desktop'
import { gameCoverSources, mediaSource, type GameInfo } from '@/game-settings/info'

const props = defineProps<{ info: GameInfo, game?: GameResource, installedVersionText: string }>()
const t = useUiText()
const { source: cover, fallback: fallbackCover } = useGameImage(() => props.game, 'background', () => gameCoverSources(props.info))
const { source: icon, fallback: fallbackIcon } = useGameImage(() => props.game, 'icon', () => [mediaSource(props.info.icon)])
</script>

<template>
  <header class="portrait" :class="{ illustrated: cover }">
    <img v-if="cover" :key="cover" class="art" :src="cover" alt="" @error="fallbackCover" />
    <div class="identity">
      <img v-if="icon" :key="icon" class="icon" :src="icon" alt="" @error="fallbackIcon" />
      <h2><bdi>{{ info.displayName.trim() || game?.name || t('game.settings.noGameSelected') }}</bdi></h2>
      <small>{{ t('game.info.installedVersion') }} · <bdi>{{ installedVersionText }}</bdi></small>
    </div>
  </header>
</template>

<style scoped>
.portrait { position: relative; display: flex; align-items: end; isolation: isolate; flex: none; padding: 1.7rem 1.15rem 1.15rem; overflow: hidden; }
.illustrated { min-height: 13rem; color: #fff9ef; }
.art { position: absolute; inset: 0; z-index: -2; width: 100%; height: 100%; object-fit: cover; object-position: 60% center; }
.illustrated::before { content: ''; position: absolute; inset: 0; z-index: -1; background: linear-gradient(0deg,#161512ed 0%,#16151288 62%,transparent); }
.identity { min-width: 0; }
h2 { margin: 0; font: 650 clamp(1.1rem,2.3vw,1.65rem)/1.2 var(--book-type); overflow-wrap: anywhere; }
small { display: block; margin-top: .5rem; font-size: .75rem; opacity: .82; overflow-wrap: anywhere; }
.icon { display: block; width: 2rem; height: 2rem; object-fit: cover; margin-bottom: .65rem; border-radius: .3rem; }
@media (max-width: 40rem) { .portrait { padding: .8rem .45rem; } .illustrated { min-height: 6.25rem; } h2 { font-size: .9rem; } small { font-size: .65rem; } }
</style>
