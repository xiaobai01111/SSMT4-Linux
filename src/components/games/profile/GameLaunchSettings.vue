<script setup lang="ts">
import 'daisyui/components/alert.css'
import 'daisyui/components/badge.css'
import 'daisyui/components/button.css'
import 'daisyui/components/card.css'
import 'daisyui/components/collapse.css'
import 'daisyui/components/loading.css'
import 'daisyui/components/toggle.css'
import AppIcon from '@/components/icons/AppIcon.vue'
import GameEditorSection from '@/components/games/profile/GameEditorSection.vue'
import GamePathInput from '@/components/games/GamePathInput.vue'
import GameEntryConflict from '@/components/games/GameEntryConflict.vue'
import GamePrefixSettings from '@/components/games/profile/GamePrefixSettings.vue'
import { useGameRulesPreview } from '@/composables/games/useGameRulesPreview'
import type { GameInstallStatus } from '@/desktop/bridge'
import { gameImportIssue } from '@/features/games/error'
import type { GameLaunch } from '@/features/games/launch'
import { migotoImporterLabel, migotoTargetIssue } from '@/features/games/migoto'
import type { GameProfile } from '@/features/games/profile'
import type { MigotoSnapshot } from '@/features/mods/migoto'
import { runtimeProtocol, type GameRuntime } from '@/features/games/runtime'
import { defaultArgumentTokens } from '@/shared/runtimeDeclarations'
import { useVersionJobsStore } from '@/stores/downloads/versionJobs'

const props = defineProps<{
  gameId?: string, installation?: GameInstallStatus['installed'], imported?: GameInstallStatus['imported'], runtime: GameRuntime, synchronized: boolean,
  info: GameProfile['info']
}>()
const emit = defineEmits<{ receipt: [text: string], restoreEntry: [] }>()
const model = defineModel<GameLaunch>({ required: true })
const t = useUiText()
const standalone = computed(() => props.imported?.associated === false ? props.imported : undefined)
const managedPrefix = computed(() => props.installation?.prefix ?? standalone.value?.prefix)
const entryInPrefix = computed(() => props.installation?.entryInPrefix === true)
const prefixLauncher = computed(() => !entryInPrefix.value && props.installation?.online === true ? props.installation.prefixLauncher : undefined)
const { preview: rules } = useGameRulesPreview(() => props.gameId, () => props.installation?.jobId)
const appliedRules = computed(() => rules.value?.phase === 'applied' ? rules.value : null)
const launcherGuideId = useId()
const launcherTitle = computed(() => t('game.launch.prefixLauncher.title', { name: prefixLauncher.value?.name ?? '' }))
const jobs = useVersionJobsStore()
const canDownloadInstaller = Boolean(window.ssmt4Desktop?.downloads?.enqueueLauncherInstaller)
const downloadingInstaller = ref(false)
const installerDestination = shallowRef<{ installationJobId: string, path: string }>()

async function downloadLauncherInstaller() {
  const { gameId, installation } = props
  if (!canDownloadInstaller || !gameId || !installation || !prefixLauncher.value || downloadingInstaller.value) return
  downloadingInstaller.value = true
  try {
    const job = await jobs.enqueueLauncherInstaller(gameId, installation.jobId)
    if (job?.kind === 'launcherInstaller' && 'destinationPath' in job && typeof job.destinationPath === 'string')
      installerDestination.value = { installationJobId: installation.jobId, path: job.destinationPath }
  } finally {
    downloadingInstaller.value = false
  }
}

const migotoGames = shallowRef<MigotoSnapshot['importers']>([])
const importer = computed(() => migotoGames.value.find(entry => entry.gameId === props.gameId))
const migotoIssue = computed(() => runtimeProtocol(props.runtime) !== 'windows' ? 'game.launch.migotoUnavailable'
  : migotoTargetIssue(props.installation, props.imported, importer.value?.taskId))
const migotoHint = computed(() => {
  if (migotoIssue.value) return t(migotoIssue.value)
  if (!importer.value) return t('game.launch.migotoUnsupported')
  const hint = t('game.launch.migotoHint')
  return entryInPrefix.value || prefixLauncher.value ? `${hint} ${t('game.launch.prefixLauncher.migoto')}` : hint
})
onMounted(async () => {
  // 支持关系从当前资源登记读取，不根据游戏名称或可执行文件名推断。
  const snapshot = await window.ssmt4Desktop?.modManagement?.read().catch(() => undefined)
  if (snapshot && !('error' in snapshot)) migotoGames.value = snapshot.importers
})

const { paths, conflict } = useGameLaunchPaths(() => ({
  gameId: props.gameId, installation: props.installation, imported: standalone.value,
  executable: entryInPrefix.value ? '' : model.value.executable, mode: props.runtime.mode,
  prefix: prefixLauncher.value || standalone.value ? model.value.prefix : undefined,
}))
const placeholders = shallowRef<string[]>(defaultArgumentTokens)
const tokenFailure = ref(false)
watch(() => props.gameId, async (id, _, onCleanup) => {
  let current = true
  onCleanup(() => { current = false })
  placeholders.value = defaultArgumentTokens
  tokenFailure.value = false
  const read = import.meta.client ? window.ssmt4Desktop?.gameProfiles?.runtimeTokens : undefined
  if (!id || !read) return
  placeholders.value = []
  const reply = await read(id).catch(() => undefined)
  if (!current) return
  if (reply && 'value' in reply) placeholders.value = reply.value
  else if (window.ssmt4Desktop?.gameProfiles?.runtimeTokens) tokenFailure.value = true
}, { immediate: true })
// 独立安装的 C: 启动器不需要访问关联正文即可预览。
const previewIssue = computed(() => entryInPrefix.value ? undefined : gameImportIssue(props.imported?.state))
const { command, error, pending } = useGameCommandPreview(() => ({
  gameId: props.gameId, target: [props.installation, props.imported], launch: model.value, runtime: props.runtime,
  blocked: previewIssue.value,
}))
const previewOpen = ref(false)
useFeedbackNotice(() => previewOpen.value && !pending.value && error.value ? {
  type: 'error', title: t('game.launch.commandPreview'), text: t(error.value),
} : undefined)

const argsInput = ref<HTMLInputElement>()
const usedArgsInput = ref(false)
function insertToken(token: string) {
  const field = argsInput.value
  if (!field) return
  const text = model.value.args
  const start = usedArgsInput.value ? field.selectionStart ?? text.length : text.length
  const end = usedArgsInput.value ? field.selectionEnd ?? start : start
  const before = text.slice(0, start)
  const after = text.slice(end)
  // 在已有参数末尾追加时分隔参数；中间插入时保留用户的引号、路径分隔和选区。
  const inserted = before && end === text.length && !/\s$/.test(before) && start === end ? ` ${token}` : token
  model.value.args = before + inserted + after
  nextTick(() => {
    field.focus()
    field.setSelectionRange(start + inserted.length, start + inserted.length)
  })
}

// 只在组件内按对象身份分配行号；允许空键或重名，不把视图标识混入配置 JSON。
const rowIds = new WeakMap<object, number>()
let nextId = 0
function rowId(row: GameLaunch['env'][number]) {
  const known = rowIds.get(row)
  if (known !== undefined) return known
  rowIds.set(row, ++nextId)
  return nextId
}
</script>

<template>
  <div class="launch-page">
    <GameEntryConflict v-if="conflict" :conflict="conflict" @restore="emit('restoreEntry')" />
    <section v-if="prefixLauncher" class="card card-border launch-panel launcher-guide" :aria-labelledby="launcherGuideId">
      <h3 :id="launcherGuideId">{{ launcherTitle }}</h3>
      <dl class="editor-help">
        <dt>{{ t('game.prefix.wineTitle') }}</dt>
        <dd><bdi class="technical" dir="ltr">{{ model.prefix || managedPrefix }}</bdi></dd>
        <dt>{{ t('game.install.gameDirectory') }}</dt>
        <dd><bdi class="technical" dir="ltr">{{ installation?.gameDir }}</bdi></dd>
      </dl>
      <ol class="launcher-steps editor-help">
        <li>
          {{ t('game.launch.prefixLauncher.downloadHint') }}
          <button class="btn btn-sm" type="button" :disabled="!canDownloadInstaller || !gameId || downloadingInstaller" @click="downloadLauncherInstaller">
            {{ t('game.launch.prefixLauncher.download') }}
          </button>
          <p v-if="!canDownloadInstaller">{{ t('download.desktopOnly') }}</p>
          <p v-if="installerDestination && installerDestination.installationJobId === installation?.jobId" role="status">
            {{ t('download.launcherInstaller.destination') }} <bdi class="technical" dir="ltr">{{ installerDestination.path }}</bdi><br />
            {{ t('game.launch.prefixLauncher.downloadProgress') }}
          </p>
        </li>
        <li>
          {{ t('game.launch.prefixLauncher.install') }}
        </li>
        <li>
          {{ t('game.launch.prefixLauncher.executable') }}
          <bdi class="technical" dir="ltr">drive_c/{{ prefixLauncher.path }}</bdi>
          {{ t('game.launch.prefixLauncher.alternateLayout') }}
          <bdi class="technical" dir="ltr">pfx/drive_c/{{ prefixLauncher.path }}</bdi>
        </li>
        <li>{{ t('game.launch.prefixLauncher.play') }}</li>
      </ol>
      <p class="editor-help">{{ t('game.launch.prefixLauncher.restrictions') }}</p>
    </section>

    <GameEditorSection :title="t('game.launch.options')">
      <div class="launch-stack">
        <div class="card card-border launch-panel">
          <div class="editor-fields">
            <GamePathInput v-model="model.executable" :label="t('game.launch.executable')" kind="file" :show-picker="model.systemPicker"
              :default-path="paths?.executable" :default-label="t('game.launch.autoPath')" :readonly="entryInPrefix"
              :placeholder="t(prefixLauncher ? 'game.launch.prefixLauncher.autoExecutable' : 'game.launch.managedExecutable')" />
            <GamePathInput v-model="model.cwd" :label="t('game.launch.cwd')" kind="directory" :show-picker="model.systemPicker"
              :default-path="paths?.cwd" :default-label="t('game.launch.autoPath')" />
          </div>
          <p v-if="!entryInPrefix && !prefixLauncher && !imported?.prefixLauncher && (installation || imported)" class="editor-help">
            {{ t('game.launch.relativeEntryHint') }}
          </p>
          <p class="editor-help">{{ t('game.launch.gameDirHint') }}</p>
          <p v-if="appliedRules?.launcher" class="editor-help">
            <span class="badge badge-ghost badge-sm">{{ t('game.rules.launcher') }}</span>
            <bdi class="technical wrap-anywhere">{{ appliedRules.launcher }}</bdi>
          </p>
          <div class="panel-footer">
            <label class="panel-toggle">
              <span>{{ t('game.launch.systemPicker') }}</span>
              <input v-model="model.systemPicker" class="toggle toggle-sm" type="checkbox" />
            </label>
          </div>
        </div>

        <div class="card card-border launch-panel">
          <label class="editor-field">{{ t('game.launch.args') }}
            <input ref="argsInput" v-model="model.args" type="text" class="input input-sm technical" dir="ltr"
              placeholder="%command%" @focus="usedArgsInput = true" />
          </label>
        </div>

        <div class="card card-border launch-panel">
          <div class="panel-toggle">
            <span>{{ t('settings.navigation.modManagement') }}</span>
            <span v-if="model.migotoEnabled">{{ migotoImporterLabel(model.migotoMode, importer) }}</span>
            <NuxtLink v-if="gameId && synchronized" class="btn btn-sm loader-settings"
              :to="{ name: 'settings', query: { section: 'mod-management', game: gameId } }">
              {{ t('mods.settings.openMigotoManager') }}
            </NuxtLink>
          </div>
          <p class="editor-help">{{ migotoHint }}</p>
        </div>

        <div class="card card-border launch-list">
          <details class="collapse collapse-arrow launch-collapse">
            <summary class="collapse-title">
              <span class="collapse-label">{{ t('game.launch.insertToken') }}</span>
            </summary>
            <div class="collapse-content">
              <p v-if="tokenFailure" class="editor-help" role="alert">{{ t('game.profile.readFailed') }}</p>
              <div v-else-if="placeholders.length" class="token-tray" role="group" :aria-label="t('game.launch.insertToken')">
                <div class="token-list">
                  <button v-for="token in placeholders" :key="token" type="button" class="btn btn-xs token-btn technical" @click="insertToken(token)">{{ token }}</button>
                </div>
              </div>
            </div>
          </details>

          <details class="collapse collapse-arrow launch-collapse" @toggle="previewOpen = ($event.currentTarget as HTMLDetailsElement).open">
            <summary class="collapse-title">
              <span id="launch-command-preview-title" class="collapse-label">{{ t('game.launch.commandPreview') }}</span>
              <span v-if="pending" class="loading loading-spinner loading-xs" aria-hidden="true" />
            </summary>
            <div class="collapse-content">
              <p v-if="previewIssue" class="alert alert-soft alert-warning" role="status">{{ t(previewIssue) }}</p>
              <output v-else-if="pending || !error" id="launch-command-preview" aria-labelledby="launch-command-preview-title" class="technical command-preview" :class="{ muted: !command && !pending }" dir="ltr">
                {{ pending ? t('game.launch.previewPending') : command || t('game.launch.previewNeedsExecutable') }}
              </output>
            </div>
          </details>
        </div>
      </div>
    </GameEditorSection>

    <GameEditorSection :title="t('game.launch.scripts')">
      <div class="card card-border launch-panel">
        <div class="editor-fields">
          <GamePathInput v-model="model.preScript" :label="t('game.launch.preScript')" kind="file" :show-picker="model.systemPicker" />
          <GamePathInput v-model="model.postScript" :label="t('game.launch.postScript')" kind="file" :show-picker="model.systemPicker" />
        </div>
        <p class="editor-help">{{ t('game.launch.scriptsHint') }}</p>
      </div>
    </GameEditorSection>

    <GamePrefixSettings v-model="model.prefix" :game-id="gameId" :managed="installation" :imported-prefix="standalone?.prefix"
      :synchronized="synchronized" :show-picker="model.systemPicker" @receipt="emit('receipt', $event)" />

    <GameEditorSection :title="t('game.launch.environment')">
      <div class="card card-border launch-panel">
        <div class="panel-head">
          <p class="editor-help">{{ t('game.launch.environmentHint') }}</p>
          <button type="button" class="btn btn-sm" @click="model.env.push({ key: '', value: '' })">
            <AppIcon name="plus" />{{ t('game.launch.addVariable') }}
          </button>
        </div>
        <p v-if="appliedRules?.launchEnvironmentError" class="editor-help" role="alert">{{ t(appliedRules.launchEnvironmentError) }}</p>
        <div v-if="appliedRules?.launchEnvironment?.length" class="env-list">
          <p class="editor-help">{{ t('game.rules.injectedEnvironment') }}</p>
          <ul class="env-list">
            <li v-for="{ key, value } in appliedRules.launchEnvironment" :key="key" class="variable-row">
              <bdi class="technical">{{ key }}={{ value }}</bdi>
              <span v-if="model.env.some(row => row.key === key)" class="badge badge-ghost badge-sm">{{ t('game.rules.overriddenByCustom') }}</span>
            </li>
          </ul>
        </div>
        <p v-if="!model.env.length" class="empty-env">{{ t('game.launch.environmentEmpty') }}</p>
        <div v-else class="env-list">
          <div v-for="(row, index) in model.env" :key="rowId(row)" class="variable-row">
            <label class="editor-field">{{ t('game.launch.variableName') }}<input v-model="row.key" type="text" class="input input-sm technical" dir="ltr" placeholder="KEY" /></label>
            <label class="editor-field">{{ t('game.launch.variableValue') }}<input v-model="row.value" type="text" class="input input-sm technical" dir="ltr" placeholder="VALUE" /></label>
            <button type="button" class="btn btn-sm btn-ghost danger-btn" :aria-label="t('game.launch.removeVariableAt', { n: index + 1 })" @click="model.env.splice(index, 1)">{{ t('game.launch.removeVariable') }}</button>
          </div>
        </div>
      </div>
    </GameEditorSection>
  </div>
</template>

<style scoped>
.launch-page {
  --tile-bg: light-dark(#fffefa, #2b2c28);
  --color-info: light-dark(#0864ac, #6cb4ff);
  --color-info-content: light-dark(#fff, #06213a);
  --color-warning: light-dark(#8e481f, #e8a674);
  --color-warning-content: light-dark(#fff, #291508);
  --color-error: light-dark(#942e23, #ffb1a7);
  --color-error-content: light-dark(#fff, #301310);
}
.launch-stack { display: grid; gap: 0.75rem; }
.launch-panel {
  display: grid;
  gap: 0.65rem;
  padding: 0.9rem 1rem;
  border-color: var(--book-rule);
  background: var(--tile-bg);
}
.launch-panel > .editor-help { margin: 0; }
.launcher-guide { margin-block-end: 0.75rem; }
.launcher-guide :is(h3, dd, li p) { margin: 0; }
.launcher-guide dt { font-weight: 650; }
.launcher-guide dd + dt { margin-block-start: 0.35rem; }
.launcher-steps { list-style: decimal; padding-inline-start: 1.2rem; }
.launcher-steps li + li { margin-block-start: 0.35rem; }
.panel-footer { padding-top: 0.6rem; border-top: 1px solid var(--book-rule); }
.panel-toggle {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem;
  font-size: 0.84rem;
  cursor: pointer;
}
.panel-toggle input { flex: none; margin: 0; }
.panel-toggle input:checked { color: var(--book-mark); }
.launch-list {
  border-color: var(--book-rule);
  background: var(--tile-bg);
}
.launch-collapse {
  border-radius: 0;
}
.launch-collapse + .launch-collapse {
  border-top: 1px solid var(--book-rule);
}
.launch-collapse:has(> summary:focus-visible) {
  outline: none;
}
.launch-collapse > .collapse-title {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  min-height: 0;
  padding: 0.8rem 2.75rem 0.8rem 1rem;
  color: var(--book-ink);
  font-size: 0.84rem;
  font-weight: 550;
  list-style: none;
}
.launch-collapse:first-child > .collapse-title {
  border-start-start-radius: calc(var(--radius-box) - 1px);
  border-start-end-radius: calc(var(--radius-box) - 1px);
}
.launch-collapse:last-child:not([open]) > .collapse-title {
  border-end-start-radius: calc(var(--radius-box) - 1px);
  border-end-end-radius: calc(var(--radius-box) - 1px);
}
.launch-collapse > .collapse-title:hover {
  background: color-mix(in srgb, var(--book-spine) 65%, transparent);
}
.launch-collapse > .collapse-title:focus-visible {
  outline-offset: -2px;
}
.launch-collapse > .collapse-title::after {
  color: var(--book-mark);
  inset-inline-end: 1.15rem;
}
.launch-collapse > .collapse-content {
  padding: 0 1rem;
}
.launch-collapse[open] > .collapse-content {
  padding: 0 1rem 0.9rem;
}
.collapse-label {
  min-width: 0;
}
.token-tray {
  padding: 0.55rem 0.7rem;
  border: 1px solid var(--book-rule);
  border-radius: var(--radius-box);
  background: var(--book-spine);
}
.token-list {
  display: flex;
  flex-wrap: wrap;
  gap: 0.375rem;
}
.token-btn {
  border-color: var(--book-rule);
  background: var(--tile-bg);
  color: var(--book-ink);
  font-weight: 500;
}
.token-btn:hover { border-color: var(--book-mark); color: var(--book-mark); }
.command-preview {
  display: block;
  padding: 0.65rem 0.8rem;
  border: 1px solid var(--book-rule);
  border-radius: var(--radius-box);
  background: var(--book-spine);
  font-size: 0.8125rem;
  line-height: 1.55;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  user-select: text;
}
.command-preview.muted { color: var(--book-muted); }
.panel-head { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 0.5rem 0.75rem; }
.panel-head .editor-help { margin: 0; }
.panel-head .btn svg { inline-size: 0.95rem; block-size: 0.95rem; }
.empty-env {
  margin: 0;
  padding: 1.25rem 0.75rem;
  border: 1px dashed var(--book-rule);
  border-radius: var(--radius-box);
  color: var(--book-muted);
  font-size: 0.8125rem;
  text-align: center;
}
.env-list { display: grid; gap: 0.5rem; }
.variable-row {
  display: flex;
  align-items: end;
  flex-wrap: wrap;
  gap: 0.5rem;
  padding: 0.65rem 0.75rem;
  border: 1px solid var(--book-rule);
  border-radius: var(--radius-box);
  background: var(--book-spine);
}
.variable-row label { min-width: 0; flex: 1 1 10rem; }
.danger-btn { color: var(--color-error); }
.danger-btn:hover:not(:disabled) { background: color-mix(in srgb, var(--color-error) 14%, transparent); }
.launch-page :deep(.btn) { font-weight: 500; }
.launch-page :deep(.btn:disabled) {
  color: var(--book-muted);
  border-color: color-mix(in srgb, var(--book-rule) 65%, transparent);
  background: color-mix(in srgb, var(--book-spine) 75%, transparent);
  opacity: 0.72;
}
@media (prefers-reduced-motion: reduce) {
  .launch-collapse[open] > .collapse-title::after {
    transform: translateY(-50%) rotate(225deg);
  }
}
</style>
