<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/card.css'
import 'daisyui/components/loading.css'
import { useGameRulesPreview } from '@/composables/games/useGameRulesPreview'
import { errorText } from '@/desktop/bridge'
import { handledFailure } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import { gameErrorKey } from '@/features/games/error'
import { startGameMaintenance } from '@/features/games/maintenance'

const props = defineProps<{ gameId: string, gameName?: string, jobId: string, locked: boolean }>()
const t = useUiText(), pending = ref(false)
const { preview, reading, refresh, clear } = useGameRulesPreview(() => props.gameId, () => props.jobId)
const labels = { disable: 'game.rules.disableFile', install: 'game.rules.installFile', launcher: 'game.rules.launcher', middleware: 'game.rules.middlewareUnsupported',
  set_field: 'game.rules.setField', replace_text: 'game.rules.replaceText', steam_deck: 'game.rules.launchEnvironment' }
const launchEnv = computed(() => preview.value?.launchEnvironment?.map(({ key, value }) => key + '=' + value).join(' · '))
const busy = computed(() => props.locked || pending.value || reading.value)
const canApply = computed(() => preview.value?.phase === 'applying' ||
  (preview.value?.phase === 'ready' && preview.value.rules.length > 0))

async function run(op: 'apply' | 'restore') {
  const bridge = window.ssmt4Desktop?.downloads
  const displayed = preview.value
  if (!bridge || busy.value || !displayed) return
  const { gameId, gameName, jobId } = props
  const fallback = 'game.maintenance.rulesFailed'
  pending.value = true
  // 先撤下旧预览；同一安装的终态会从宿主重新读取回执。
  clear()
  try {
    await startGameMaintenance({ gameId, gameName, jobId, action: op },
      () => op === 'apply' ? bridge.applyRules(gameId, jobId, displayed.revision) : bridge.restoreRules(gameId, jobId),
      { unavailable: fallback, t })
  } catch (cause) {
    const notice = gameErrorKey(cause) ?? errorText(cause, fallback)
    handledFailure('game_maintenance', cause, { notice, gameId, taskId: jobId })
    showNotification('error', t(op === 'apply' ? 'game.maintenance.apply' : 'game.maintenance.restore'), t(notice))
  } finally { pending.value = false }
}
</script>

<template>
  <section class="card card-border rules-card">
    <div class="card-head">
      <h3>{{ t('game.rules.title') }}</h3>
      <button type="button" class="btn btn-sm" :disabled="busy" @click="refresh">
        <span v-if="reading || pending" class="loading loading-spinner loading-xs" aria-hidden="true" />
        {{ t('game.rules.preview') }}
      </button>
    </div>
    <template v-if="preview">
      <p v-if="preview.phase === 'ready' && !preview.rules.length" class="editor-help">{{ t('game.rules.noMatch') }}</p>
      <div v-else class="rules-summary">
        <span v-if="preview.phase === 'ready'" class="badge badge-ghost">{{ t('game.rules.notApplied') }} · {{ t('game.rules.downloadBytes') }} · <span class="technical">{{ preview.bytes }}</span></span>
        <span v-else class="badge badge-soft" :class="preview.phase === 'applied' ? 'badge-success' : 'badge-warning'">
          {{ t(preview.phase === 'applied' ? 'game.rules.applied' : 'game.rules.incomplete') }}
        </span>
        <span v-if="preview.launcher" class="badge badge-ghost">{{ t('game.rules.launcher') }} · <bdi class="technical">{{ preview.launcher }}</bdi></span>
        <bdi v-if="preview.phase !== 'ready' && launchEnv" class="technical">{{ launchEnv }}</bdi>
      </div>
      <p v-if="preview.launchEnvironmentError" class="editor-help" role="alert">{{ t(preview.launchEnvironmentError) }}</p>
      <ol v-if="preview.rules.length" class="rules-list">
        <li v-for="(rule, i) in preview.rules" :key="i">
          <span class="badge badge-sm badge-ghost">{{ t(labels[rule.action]) }}</span>
          <bdi class="technical">{{ rule.action === 'steam_deck' ? launchEnv : rule.path }}</bdi>
          <span v-if="rule.action === 'disable'" class="technical"> → <bdi>{{ rule.path }}.disable</bdi></span>
          <span v-if="rule.to !== undefined" class="technical">{{ rule.key_path?.join('.') }}{{ rule.from === undefined ? '' : ` ${JSON.stringify(rule.from)}` }} → {{ JSON.stringify(rule.to) }}</span>
        </li>
      </ol>
      <ul v-else-if="preview.paths.length" class="rules-paths">
        <li v-for="path in preview.paths" :key="path" class="technical"><bdi>{{ path }}</bdi></li>
      </ul>
      <div v-if="canApply || preview.phase !== 'ready'" class="editor-actions">
        <button v-if="canApply" type="button" class="btn btn-sm btn-primary" :disabled="busy || preview.blocked"
          @click="run('apply')">{{ t('game.maintenance.apply') }}</button>
        <button v-if="preview.phase !== 'ready'" type="button" class="btn btn-sm" :disabled="busy" @click="run('restore')">{{ t('game.maintenance.restore') }}</button>
      </div>
    </template>
  </section>
</template>

<style scoped>
.rules-card {
  display: grid;
  gap: 0.75rem;
  padding: 1rem 1.15rem;
  border-color: var(--book-rule);
  background: var(--tile-bg, var(--book-paper));
}
.card-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
}
h3 { margin: 0; font: 650 1.05rem/1.4 var(--book-type); }
.rules-summary { display: flex; flex-wrap: wrap; gap: 0.45rem; }
.rules-list, .rules-paths {
  display: grid;
  gap: 0.4rem;
  margin: 0;
  padding: 0.65rem 0.8rem;
  list-style: none;
  border: 1px solid var(--book-rule);
  border-radius: var(--radius-box);
  background: var(--book-spine);
  font-size: 0.8125rem;
}
.rules-list li { display: flex; flex-wrap: wrap; align-items: baseline; gap: 0.35rem 0.5rem; overflow-wrap: anywhere; }
.rules-paths li { overflow-wrap: anywhere; color: var(--book-muted); }
</style>
