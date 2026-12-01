<script setup lang="ts">
import type { GameResource } from '@/desktop/bridge'
import { mediaSource } from '@/features/games/info'

const props = defineProps<{ game: GameResource }>()
const saved = useSavedGameInfo()
const { source: image, fallback } = useGameImage(
  () => props.game, 'icon', () => [mediaSource(saved.infoFor(props.game)?.icon)],
)
</script>

<template>
  <span class="game-icon" aria-hidden="true">
    <img v-if="image" :key="image" :src="image" alt="" draggable="false" @error="fallback" />
    <span v-else>{{ Array.from(saved.name(game).trim())[0] }}</span>
  </span>
</template>

<style scoped>
.game-icon {
  display: grid;
  place-items: center;
  flex: none;
  aspect-ratio: 1;
  overflow: hidden;
  border-radius: inherit;
  background: var(--selected);
  color: var(--text);
  font-weight: 650;
}
.game-icon img { width: 100%; height: 100%; object-fit: cover; }
</style>
