<script setup lang="ts">
import 'daisyui/components/badge.css'
import 'daisyui/components/card.css'
import 'daisyui/components/loading.css'
import { errorText, replyValue, type GameRulesPreview } from '@/desktop/bridge'
import { handledFailure } from '@/diagnostics/operations'
import { showNotification } from '@/features/feedback/notifications'
import { gameErrorKey } from '@/features/games/error'
import { startGameMaintenance } from '@/features/games/maintenance'

const props = defineProps<{ gameId: string, gameName?: string, jobId: string, locked: boolean }>()
const t = useUiText(), preview = ref<GameRulesPreview | null>(null), pending = ref(false), previewError = ref('')
const labels = { disable: 'game.rules.disableFile', install: 'game.rules.installFile', launcher: 'game.rules.launcher', middleware: 'game.rules.middlewareUnsupported',
  set_field: 'game.rules.setField', replace_text: 'game.rules.replaceText', steam_deck: 'game.rules.launchEnvironment' }
const steamDeckEnv = 'STEAMDECK=1 · SteamOS=1'
const busy = computed(() => props.locked || pending.value)
useFeedbackNotice(() => previewError.value ? {
  type: 'error', title: t('game.rules.preview'), text: t(previewError.value),
  action: { label: t('game.common.retry'), run: () => run('preview'), disabled: () => busy.value },
} : undefined)
let mounted = true
onBeforeUnmount(() => { mounted = false })

async function run(op: 'preview' | 'apply' | 'restore') {
  const bridge = window.ssmt4Desktop?.downloads
  if (!bridge || busy.value) return
  const { gameId, gameName, jobId } = props
  const displayed = preview.value
  const fallback = op === 'preview' ? 'game.rules.previewFailed' : 'game.maintenance.rulesFailed'
  pending.value = true
  try {
    // 应用只能引用用户当前查看的修订，还原只需游戏和安装代次。
    if (op === 'preview') {
      preview.value = await replyValue(bridge.previewRules(gameId, jobId), fallback)
      previewError.value = ''
    } else if (displayed) {
      await startGameMaintenance({ gameId, gameName, jobId, action: op },
        () => op === 'apply' ? bridge.applyRules(gameId, jobId, displayed.revision) : bridge.restoreRules(gameId, jobId),
        { unavailable: fallback, t })
      preview.value = null
    }
  } catch (cause) {
    preview.value = null
    // 预览仍是可重试的读取；未受理的命令没有可展示的维护回执。
    if (op === 'preview' && !mounted) return
    const notice = gameErrorKey(cause) ?? errorText(cause, fallback)
    const message = handledFailure('game_maintenance', cause, { notice, gameId, taskId: jobId })
    if (op === 'preview') previewError.value = message
    else showNotification('error', t(op === 'apply' ? 'game.maintenance.apply' : 'game.maintenance.restore'), t(message))
  } finally { pending.value = false }
}
</script>

<template>
  <section class="card card-border rules-card">
    <div class="card-head">
      <h3>{{ t('game.rules.title') }}</h3>
      <button type="button" class="btn btn-sm" :disabled="busy" @click="run('preview')">
        <span v-if="pending" class="loading loading-spinner loading-xs" aria-hidden="true" />
        {{ t('game.rules.preview') }}
      </button>
    </div>
    <template v-if="preview">
      <p v-if="preview.phase === 'ready' && !preview.rules.length" class="editor-help">{{ t('game.rules.noMatch') }}</p>
      <div v-else class="rules-summary">
        <span v-if="preview.phase === 'ready'" class="badge badge-ghost">{{ t('game.rules.downloadBytes') }} · <span class="technical">{{ preview.bytes }}</span></span>
        <span v-else class="badge badge-soft" :class="preview.phase === 'applied' ? 'badge-success' : 'badge-warning'">
          {{ t(preview.phase === 'applied' ? 'game.rules.applied' : 'game.rules.incomplete') }}
        </span>
        <span v-if="preview.launcher" class="badge badge-ghost">{{ t('game.rules.launcher') }} · <bdi class="technical">{{ preview.launcher }}</bdi></span>
        <bdi v-if="preview.steamDeck" class="technical">{{ steamDeckEnv }}</bdi>
      </div>
      <ol v-if="preview.rules.length" class="rules-list">
        <li v-for="(rule, i) in preview.rules" :key="i">
          <span class="badge badge-sm badge-ghost">{{ t(labels[rule.action]) }}</span>
          <bdi class="technical">{{ rule.action === 'steam_deck' ? steamDeckEnv : rule.path }}</bdi>
          <span v-if="rule.action === 'disable'" class="technical"> → <bdi>{{ rule.path }}.disable</bdi></span>
          <span v-if="rule.to !== undefined" class="technical">{{ rule.key_path?.join('.') }}{{ rule.from === undefined ? '' : ` ${JSON.stringify(rule.from)}` }} → {{ JSON.stringify(rule.to) }}</span>
        </li>
      </ol>
      <ul v-if="preview.paths.length" class="rules-paths">
        <li v-for="path in preview.paths" :key="path" class="technical"><bdi>{{ path }}</bdi></li>
      </ul>
      <div v-if="preview.rules.length || preview.phase !== 'ready'" class="editor-actions">
        <button v-if="preview.rules.length || preview.phase === 'applying'" type="button" class="btn btn-sm btn-primary"
          :disabled="busy || preview.blocked" @click="run('apply')">{{ t('game.maintenance.apply') }}</button>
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
