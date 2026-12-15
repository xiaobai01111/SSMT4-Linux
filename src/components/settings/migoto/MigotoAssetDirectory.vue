<script setup lang="ts">
import AppIcon from '@/components/icons/AppIcon.vue'
import FilePathText from '@/components/common/FilePathText.vue'
import { handledFailure } from '@/diagnostics/operations'
import { gameErrorKey } from '@/features/games/error'
import type { MigotoBridge, ModAssetInspection, ModWorkspace } from '@/features/mods/migoto'
import { formatGameDataSubdir, workspaceLayout } from '@/features/mods/model'

type AssetAction = 'check' | 'open'
const props = defineProps<{
  bridge: MigotoBridge, dataDir: string, game: string, task?: string, workspace: ModWorkspace, disabled: boolean,
}>()
const t = useUiText()
const id = useId()
const layout = computed(() => workspaceLayout(props.workspace))
const title = computed(() => t(layout.value?.title ?? 'migoto.workspace.uninstalledShort'))
const pending = ref<AssetAction>()
const failure = shallowRef<{ action?: AssetAction, text: string }>()
const result = shallowRef<ModAssetInspection | { path: string }>()
const path = computed(() => result.value?.path ?? (layout.value ? formatGameDataSubdir(props.dataDir, props.task, layout.value.mods) : ''))
const inspection = computed(() => result.value && 'exists' in result.value ? result.value : undefined)
const unavailable = computed(() => !layout.value || !props.task || props.disabled || !!pending.value)

// 目标变更会卸载卡片，旧回执及尚在退场的重试按钮不能作用于另一个任务。
let active = true
onScopeDispose(() => { active = false })

function failureKey(action: AssetAction, cause: unknown) {
  return gameErrorKey(cause) ?? (action === 'check' ? 'migoto.assets.checkFailed' : 'migoto.assets.openFailed')
}

async function run(action: AssetAction) {
  const { bridge, game, task, workspace } = props
  if (!active || !task || unavailable.value) return
  pending.value = action
  failure.value = undefined
  // 打开可能创建先前缺失的目录；旧的检测结果不再代表当前内容。
  result.value = undefined
  try {
    // 展示路径不回传；真正的目录由宿主按当前游戏和安装任务判定。
    const reply = action === 'check' ? await bridge.inspectModAssets(game, task, workspace) : await bridge.openModAssets(game, task, workspace)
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

// 页脚快捷入口与目录面板共用同一次操作及错误恢复。
defineExpose({ unavailable, openFolder: () => run('open') })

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
  <section class="asset-directory" :aria-labelledby="`${id}-heading`" :aria-busy="!!pending">
    <div class="asset-heading">
      <h4 :id="`${id}-heading`">{{ title }}</h4>
      <bdi v-if="task" class="task" dir="ltr">#{{ task }}</bdi>
    </div>
    <FilePathText v-if="path" class="managed-path" :path="path" />
    <p v-else class="field-hint">{{ t('migoto.assets.noTask') }}</p>
    <div class="asset-actions">
      <span v-if="path && !inspection?.exists" :id="`${id}-scope`" class="field-hint">{{ t('migoto.assets.scope') }}</span>
      <button type="button" class="btn btn-sm" :disabled="unavailable" @click="run('check')">
        <span v-if="pending === 'check'" class="loading loading-spinner loading-xs" aria-hidden="true" />
        <AppIcon v-else name="search" />{{ t('migoto.assets.check') }}
      </button>
      <button type="button" class="btn btn-sm btn-primary" :disabled="unavailable"
        :aria-describedby="path && !inspection?.exists ? `${id}-scope` : undefined" @click="run('open')">
        <span v-if="pending === 'open'" class="loading loading-spinner loading-xs" aria-hidden="true" />
        <AppIcon v-else name="folder" />{{ t('migoto.assets.open') }}
      </button>
    </div>
    <div v-if="inspection" class="asset-result" :class="{ missing: !inspection.exists }">
      <span role="status">{{ t(!inspection.exists ? 'migoto.assets.missing' : inspection.entries.length ? 'migoto.assets.entries' : 'migoto.assets.empty') }}</span>
      <template v-if="inspection.entries.length">
        <span class="badge badge-sm badge-ghost">{{ inspection.entries.length }}</span>
        <ul class="asset-entries" :aria-label="t('migoto.assets.entries')">
          <li v-for="entry in inspection.entries" :key="entry"><bdi dir="ltr">{{ entry }}</bdi></li>
        </ul>
      </template>
    </div>
  </section>
</template>

<style scoped>
.asset-directory {
  display: grid;
  grid-template-columns: minmax(0, 1fr);
  gap: 0.5rem;
  padding: 1rem;
  background: var(--chrome);
  border: 1px solid var(--appearance-border);
  border-radius: 0.625rem;
}

.asset-heading, .asset-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
}

h4 { margin: 0; font-size: 0.9375rem; font-weight: 600; }
.task { color: var(--appearance-muted); font: 0.75rem ui-monospace, monospace; }
.managed-path { font-size: 0.8125rem; }

.asset-actions {
  margin-block-start: 0.375rem;
  justify-content: flex-end;
}

.asset-actions .field-hint { flex: 1 1 12rem; }
.asset-result {
  border-block-start: 1px solid var(--appearance-border);
  margin-block-start: 0.375rem;
  padding-block-start: 0.75rem;
  font-size: 0.8125rem;
  color: var(--appearance-muted);
}

.asset-result.missing { color: var(--attention); }
.asset-result .badge { margin-inline-start: 0.4rem; }

.asset-entries {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 15rem), 1fr));
  gap: 0.375rem 1rem;
  padding: 0;
  margin: 0.625rem 0 0;
  list-style: none;
  color: var(--text);
  font: 0.8125rem/1.5 ui-monospace, monospace;
  user-select: text;
  max-block-size: 28dvh;
  overflow: auto;
  scrollbar-width: thin;
}

@container (max-width: 32rem) {
  .asset-actions .field-hint { flex-basis: 100%; }
  .asset-actions .btn { flex: 1 0 auto; }
}
</style>
