<script setup lang="ts">
import { handledFailure } from '@/diagnostics/operations'
import { gameErrorKey } from '@/features/games/error'
import type { MigotoBridge, ModAssetInspection } from '@/features/mods/migoto'
import { formatGameDataSubdir } from '@/features/mods/model'

type AssetAction = 'check' | 'open'
const props = defineProps<{
  bridge: MigotoBridge, dataDir: string, game: string, task?: string, folder: 'Mod' | 'ModDX12', disabled: boolean,
}>()
const t = useUiText()
const id = useId()
const title = computed(() => t(props.folder === 'Mod' ? 'migoto.assets.wwmiFolder' : 'migoto.mode.dx12Mods'))
const pending = ref<AssetAction>()
const failure = shallowRef<{ action?: AssetAction, text: string }>()
const result = shallowRef<ModAssetInspection | { path: string }>()
const path = computed(() => result.value?.path ?? formatGameDataSubdir(props.dataDir, props.task, props.folder))
const inspection = computed(() => result.value && 'exists' in result.value ? result.value : undefined)
const unavailable = computed(() => !props.task || props.disabled || !!pending.value)

// 目标变更会卸载卡片，旧回执及尚在退场的重试按钮不能作用于另一个任务。
let active = true
onScopeDispose(() => { active = false })

function failureKey(action: AssetAction, cause: unknown) {
  if (cause && typeof cause === 'object' && 'errorCode' in cause && cause.errorCode === 'MOD_ASSETS_LEGACY_CONFLICT')
    return 'migoto.assets.legacyConflict'
  return gameErrorKey(cause) ?? (action === 'check' ? 'migoto.assets.checkFailed' : 'migoto.assets.openFailed')
}

async function run(action: AssetAction) {
  const { bridge, game, task } = props
  if (!active || !task || unavailable.value) return
  pending.value = action
  failure.value = undefined
  // 打开可能创建先前缺失的目录；旧的检测结果不再代表当前内容。
  result.value = undefined
  try {
    // 展示路径不回传；真正的目录由宿主按当前游戏和安装任务判定。
    const reply = action === 'check' ? await bridge.inspectModAssets(game, task) : await bridge.openModAssets(game, task)
    if (!active) return
    if ('error' in reply) throw reply
    result.value = reply
  } catch (cause) {
    if (!active) return
    const notice = failureKey(action, cause)
    failure.value = {
      action: notice === 'migoto.workspace.bodyConflict' ? undefined : action,
      text: handledFailure('migoto_read', cause, { notice, gameId: game, taskId: task }),
    }
  } finally {
    if (active) pending.value = undefined
  }
}

useFeedbackNotice(() => {
  const current = failure.value
  if (!current) return
  const { action, text } = current
  return {
    type: 'error', title: title.value, text: t(text),
    action: action ? { label: t('settings.retry'), run: () => run(action), disabled: () => unavailable.value } : undefined,
  }
})
</script>

<template>
  <section class="field-tile" :aria-labelledby="`${id}-heading`" :aria-busy="!!pending">
    <h4 :id="`${id}-heading`" class="field-caption">{{ title }}</h4>
    <p v-if="path" class="managed-path" dir="ltr">{{ path }}</p>
    <p v-else class="field-hint">{{ t('migoto.assets.noTask') }}</p>
    <p class="field-hint">{{ t('migoto.assets.scope') }}</p>
    <div class="card-actions">
      <button type="button" class="btn btn-sm" :disabled="unavailable" @click="run('check')">
        <span v-if="pending === 'check'" class="loading loading-spinner loading-xs" aria-hidden="true" />{{ t('migoto.assets.check') }}
      </button>
      <button type="button" class="btn btn-sm" :disabled="unavailable" @click="run('open')">
        <span v-if="pending === 'open'" class="loading loading-spinner loading-xs" aria-hidden="true" />{{ t('migoto.assets.open') }}
      </button>
    </div>
    <p v-if="inspection" class="field-hint" role="status">
      {{ t(!inspection.exists ? 'migoto.assets.missing' : inspection.entries.length ? 'migoto.assets.entries' : 'migoto.assets.empty') }}
    </p>
    <ul v-if="inspection?.entries.length" class="asset-entries" :aria-label="t('migoto.assets.entries')">
      <li v-for="entry in inspection.entries" :key="entry" class="managed-path"><bdi dir="ltr">{{ entry }}</bdi></li>
    </ul>
  </section>
</template>

<style scoped>
.asset-entries { margin: 0; padding-inline-start: 1.25rem; list-style: disc; }
</style>
