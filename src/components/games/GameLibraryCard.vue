<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import GameIcon from '@/components/games/GameIcon.vue'
import type { GameResource } from '@/desktop/bridge'
import { gameCoverSources } from '@/features/games/info'

const props = defineProps<{ game: GameResource, current: boolean, pinned: boolean, busy: boolean }>()
// 操作回执由游戏库页面处理；卡片只表达用户意图。
const emit = defineEmits<{ select: [], remove: [] }>()
const t = useUiText()
const saved = useSavedGameInfo()
const name = computed(() => saved.name(props.game))
// 封面沿用首页的回退顺序；没有封面或解码失败时保留主题底纹。
const { source: cover, fallback } = useGameImage(
  () => props.game, 'background', () => gameCoverSources(saved.infoFor(props.game)),
)
</script>

<template>
  <li class="card card-border library-card" :class="{ 'is-current': current }">
    <div class="banner">
      <img v-if="cover" :key="cover" :src="cover" alt="" draggable="false" loading="lazy" @error="fallback" />
    </div>
    <div class="card-body">
      <div class="identity">
        <GameIcon :game="game" />
        <h3 class="card-title"><bdi>{{ name }}</bdi></h3>
      </div>
      <div v-if="pinned" class="card-actions">
        <button type="button" class="btn btn-sm btn-ghost remove" :disabled="busy"
          :aria-label="t('game.library.removeFromDockNamed', { name })" @click="emit('remove')">
          {{ t('game.library.removeFromDock') }}
        </button>
      </div>
    </div>
    <!-- 整张卡片就是选择入口；覆盖层是唯一的选择控件，移除按钮浮在它上方。 -->
    <button type="button" class="select-hit" :disabled="busy" :aria-pressed="current"
      :aria-label="t('game.library.selectNamed', { name })" @click="!current && emit('select')" />
  </li>
</template>

<style scoped>
.library-card {
  position: relative;
  min-width: 0;
  overflow: hidden;
  background: var(--surface);
  border-color: var(--surface-border);
  transition: transform 0.18s, border-color 0.18s, box-shadow 0.18s;
}
.library-card:hover {
  transform: translateY(-0.1875rem);
  border-color: color-mix(in srgb, var(--focus) 45%, var(--surface-border));
  box-shadow: 0 0.625rem 1.5rem color-mix(in srgb, var(--focus) 14%, transparent);
}
.library-card.is-current { border-color: color-mix(in srgb, var(--focus) 65%, var(--surface-border)); box-shadow: 0 0 0 1px color-mix(in srgb, var(--focus) 40%, transparent); }
.banner {
  position: relative;
  isolation: isolate;
  aspect-ratio: 16 / 8;
  overflow: hidden;
  background: repeating-linear-gradient(125deg, transparent 0 1.25rem, var(--selected) 1.25rem calc(1.25rem + 1px)),
    linear-gradient(120deg, var(--sidebar), color-mix(in srgb, var(--focus) 22%, var(--sidebar)));
}
.banner img { position: absolute; inset: 0; z-index: -1; width: 100%; height: 100%; object-fit: cover; transition: transform 0.4s; }
.library-card:hover .banner img { transform: scale(1.05); }
.banner::after { content: ''; position: absolute; inset: auto 0 0; z-index: -1; block-size: 55%; background: linear-gradient(to top, color-mix(in srgb, var(--surface) 88%, transparent), transparent); }
.card-body { position: relative; padding: 0 1.125rem 1.125rem; gap: 0.875rem; }
.identity { display: flex; align-items: flex-end; gap: 0.875rem; min-inline-size: 0; margin-block-start: -2rem; }
.identity .game-icon { inline-size: 4rem; block-size: 4rem; aspect-ratio: 1; border: 3px solid var(--surface); border-radius: 0.875rem; font-size: 1.5rem; box-shadow: 0 0.25rem 0.75rem rgb(0 0 0 / 0.25); }
.card-title { flex: 1; min-inline-size: 0; margin: 0; padding-block-end: 0.125rem; font-size: 1.1875rem; line-height: 1.3; overflow-wrap: anywhere; }
.card-actions { margin-block-start: auto; padding-block-start: 0.875rem; border-block-start: 1px solid var(--surface-border); }
.select-hit {
  position: absolute;
  inset: 0;
  z-index: 1;
  border: 0;
  border-radius: inherit;
  background: transparent;
  cursor: pointer;
}
.is-current .select-hit, .select-hit:disabled { cursor: default; }
.select-hit:focus-visible { outline: 2px solid var(--focus); outline-offset: -2px; }
.remove { position: relative; z-index: 2; }
.btn { border: 1px solid var(--surface-border); color: var(--text); }
.btn-ghost { border-color: transparent; color: var(--muted); }
.btn:enabled:hover { border-color: var(--focus); }
.btn:disabled { color: var(--muted); }
.btn svg { width: 1rem; height: 1rem; }
@media (prefers-reduced-motion: reduce) {
  .library-card, .banner img { transition: none; }
  .library-card:hover, .library-card:hover .banner img { transform: none; }
}
</style>
