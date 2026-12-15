<script setup lang="ts">
import 'daisyui/components/button.css'
import 'daisyui/components/modal.css'
import 'daisyui/components/input.css'
import 'daisyui/components/select.css'
import 'daisyui/components/checkbox.css'
import GameInfoSettings from '@/components/games/profile/GameInfoSettings.vue'
import GameInstallSettings from '@/components/games/install/GameInstallSettings.vue'
import GameLaunchSettings from '@/components/games/profile/GameLaunchSettings.vue'
import GameRuntimeSettings from '@/components/games/profile/GameRuntimeSettings.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import type { GameInstallStatus, GameResource } from '@/desktop/bridge'
import { showMessage, type FeedbackHandle } from '@/features/feedback/notifications'
import GameProfilePortrait from '@/components/games/profile/GameProfilePortrait.vue'
import GameEntryConflict from '@/components/games/GameEntryConflict.vue'
import { describeInstalledVersion } from '@/features/games/installVersion'
import type { GameProfile } from '@/features/games/profile'

const t = useUiText()
const { bridge: diagnostics, openingViewer, openViewer } = useLogViewer()
const props = defineProps<{
  game?: GameResource, status: GameInstallStatus | null, readError: string, reading: boolean,
  initialSection: 'info' | 'install', refresh: (id?: string) => Promise<void>,
  startLauncher?: (jobId: string) => Promise<void>, launcherBusy?: boolean,
}>()
const emit = defineEmits<{ closed: [] }>()
const dialog = useTemplateRef<HTMLDialogElement>('dialog')
const picker = useTemplateRef<HTMLInputElement>('picker')
const tools = useTemplateRef<HTMLDetailsElement>('tools')
const receipts = new Set<FeedbackHandle>()
let saveReceipt: FeedbackHandle | undefined

function showReceipt(text: string, type: 'info' | 'success' = 'success') {
  const target = dialog.value
  if (!target?.open) return
  const receipt: FeedbackHandle = showMessage(type, t(text), { dialog: target, onClose: () => receipts.delete(receipt) })
  receipts.add(receipt)
  if (text === 'game.profile.saved') saveReceipt = receipt
}

onBeforeUnmount(() => {
  dialog.value?.close()
  for (const receipt of receipts) receipt.close()
})

const sections = [
  { id: 'info', label: 'game.settings.infoTab' },
  { id: 'launch', label: 'game.settings.launchTab' },
  { id: 'runtime', label: 'game.settings.runtimeTab' },
  { id: 'install', label: 'game.settings.installTab' },
] as const
const active = ref<(typeof sections)[number]['id']>(props.initialSection)
const { draft, synchronized, readNotice, loading, saving, saveBlocked, saveConflict, loadFailed, load, save, reset, importFile, copy, download, bindEntry } =
  useGameProfile(props.game, showReceipt)
// 导入、重新关联和更正入口都以刷新后的登记为准。游戏配置页已有自己的路径查询。
const { conflict } = useGameLaunchPaths(() => {
  const { game, status } = props
  if (active.value !== 'install' || !game || status?.gameId !== game.id || status.installed || props.readError) return
  return { gameId: game.id, imported: status.imported, executable: draft.value.launch.executable,
    mode: draft.value.runtime.mode, compareOnly: true }
})

function restoreEntry() {
  // 只更新草稿。用户仍可检查其他未保存编辑，或取消并保留原来的自定义主程序。
  draft.value.launch.executable = ''
  active.value = 'launch'
  showReceipt('game.import.autoEntryDraft', 'info')
}

watch(saving, pending => {
  if (!pending) return
  saveReceipt?.close()
  saveReceipt = undefined
}, { flush: 'sync' })
useFeedbackNotice(() => active.value !== 'install' && readNotice.value ? {
  type: readNotice.value.tone, title: t('game.settings.title'), text: t(readNotice.value.text),
  action: loadFailed.value ? { label: t('game.common.retry'), run: load, disabled: () => loading.value } : undefined,
} : undefined)
const chapter = computed(() => sections.find(item => item.id === active.value)!)
const installation = computed(() => {
  const { game, status } = props
  // C: 收据的版本属于发行计划，不能作为启动器版本或关联正文版本展示。
  const launcher = status?.installed?.entryInPrefix ? t(status.installed.online
    ? 'game.import.launcherReady' : 'game.import.launcherOffline') : ''
  if (status?.imported) return { label: 'game.import.body', text: t(`game.import.${status.imported.state}`), launcher }
  if (launcher) return { label: 'game.import.launcher', text: launcher }
  return { label: 'game.info.installedVersion', text: game ? describeInstalledVersion(props, t) : t('game.settings.noGameSelected') }
})
const resetScope = ref<keyof GameProfile | 'all' | null>(null)
const profileSection = computed(() => active.value === 'install' ? null : active.value)
const importing = ref(false)
// 保存冲突时仍允许导出草稿，只有明确放弃当前编辑才会重新加载。
useFeedbackNotice(() => active.value !== 'install' && saveConflict.value ? {
  type: 'warning', title: t('game.settings.title'), text: t('game.profile.conflict'), persistent: true, dismissible: false,
  action: { label: t('game.profile.reload'), run: load, disabled: () => loading.value || importing.value },
} : undefined)
// 安装管理独立于配置草稿；切换分类也要丢弃原分类的恢复确认。
watch(active, () => { resetScope.value = null })

async function importSelection(event: Event) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = ''
  if (!file) return
  importing.value = true
  try { await importFile(file) } finally { importing.value = false }
}

function restore() {
  if (!resetScope.value) return
  reset(resetScope.value === 'all' ? undefined : resetScope.value)
  resetScope.value = null
}

// 保留窗口直到落盘回执返回，用户可以看到保存失败原因并保留草稿。
function cancel(event: Event) {
  if (saving.value) event.preventDefault()
}

onMounted(() => dialog.value?.showModal())
</script>

<template>
  <dialog ref="dialog" class="modal game-editor" aria-labelledby="game-settings-title" @cancel="cancel" @close="emit('closed')">
    <div class="modal-box editor-window">
      <aside class="editor-rail">
        <GameProfilePortrait :info="draft.info" :game="game" :install-label="installation.label" :install-text="installation.text" />
        <nav :aria-label="t('game.settings.sections')">
          <button v-for="(item, i) in sections" :key="item.id" type="button" :aria-current="active === item.id ? 'page' : undefined"
            :autofocus="item.id === initialSection" @click="active = item.id"><span aria-hidden="true">0{{ i + 1 }}</span>{{ t(item.label) }}</button>
        </nav>
        <div v-if="diagnostics" class="editor-shortcuts">
          <button id="open-game-log-viewer" class="btn btn-sm btn-ghost" type="button" :disabled="openingViewer" @click="openViewer()">
            <AppIcon name="monitor" />{{ t('settings.logs.openViewer') }}
          </button>
        </div>
      </aside>
      <header class="editor-heading">
        <div><small id="game-settings-title">{{ t('game.settings.title') }}</small><h2 id="editor-chapter">{{ t(chapter.label) }}</h2></div>
        <span v-if="active !== 'install' && !loading && !loadFailed" class="editor-sync" :class="{ changed: !synchronized }">{{ t(synchronized ? 'game.settings.synchronized' : 'game.settings.unsaved') }}</span>
        <form method="dialog"><button class="btn btn-ghost btn-sm btn-square" :disabled="saving" :aria-label="t('game.common.close')" :title="t('game.common.close')"><AppIcon name="close" /></button></form>
      </header>
      <section :key="active" class="editor-content" aria-labelledby="editor-chapter" :inert="saving">
        <GameInstallSettings v-if="active === 'install'" :game-id="game?.id" :game-name="draft.info.displayName.trim() || game?.name"
          :bind-entry="bindEntry" :entry-conflict="!!conflict"
          :status="status" :read-error="readError" :reading="reading" :refresh="refresh" :start-launcher="startLauncher" :launcher-busy="launcherBusy">
          <template #entry>
            <GameEntryConflict v-if="conflict" :conflict="conflict" @restore="restoreEntry" />
          </template>
        </GameInstallSettings>
        <p v-else-if="loading" role="status">{{ t('game.common.loading') }}</p>
        <template v-else-if="!loadFailed">
          <GameInfoSettings v-if="active === 'info'" v-model="draft.info" :game="game"
            :install-label="installation.label" :install-text="installation.text" :launcher-status="installation.launcher" />
          <GameLaunchSettings v-else-if="active === 'launch'" v-model="draft.launch" :game-id="game?.id"
            :info="draft.info" :runtime="draft.runtime" :synchronized="synchronized" :installation="status?.installed" :imported="status?.imported"
            @restore-entry="restoreEntry" @receipt="showReceipt" />
          <GameRuntimeSettings v-else v-model="draft.runtime" />
        </template>
      </section>
      <footer class="editor-footer">
        <template v-if="active === 'install'">
          <span class="editor-message">{{ t('game.settings.installHint') }}</span>
          <form method="dialog"><button class="btn btn-sm" :disabled="saving">{{ t('game.common.close') }}</button></form>
        </template>
        <div v-else-if="resetScope" class="reset-prompt" role="group" :aria-label="t('game.settings.confirmReset')">
          <strong>{{ t(resetScope === 'all' ? 'game.settings.resetAllQuestion' : 'game.settings.resetSectionQuestion') }}</strong>
          <button class="btn btn-sm" type="button" @click="resetScope = null">{{ t('game.common.cancel') }}</button>
          <button class="btn btn-sm" type="button" @click="restore">{{ t('game.settings.confirmReset') }}</button>
        </div>
        <template v-else>
          <details v-if="!loading && !loadFailed" ref="tools" class="editor-tools" :inert="saving">
            <summary class="btn btn-sm">{{ t('game.settings.tools') }} ▴</summary>
            <div class="tool-menu" @click="tools?.removeAttribute('open')">
              <button type="button" :disabled="importing" @click="picker?.click()">{{ t('game.settings.importProfile') }}</button>
              <button type="button" @click="download">{{ t('game.settings.exportProfile') }}</button>
              <button type="button" @click="copy">{{ t('game.settings.copyProfile') }}</button>
              <hr />
              <button type="button" @click="resetScope = profileSection">{{ t('game.settings.resetSection') }}</button>
              <button type="button" @click="resetScope = 'all'">{{ t('game.settings.resetAll') }}</button>
              <small>{{ t('game.settings.sharingHint') }}</small>
            </div>
          </details>
          <input ref="picker" type="file" hidden accept=".toml,application/toml,.json,application/json" :aria-label="t('game.settings.importProfile')" @change="importSelection" />
          <span class="editor-message">{{ t('game.settings.localOnly') }}</span>
          <form method="dialog"><button class="btn btn-sm" :disabled="saving">{{ t('game.common.cancel') }}</button></form>
          <button v-if="!loadFailed" type="button" class="btn btn-sm btn-primary" :disabled="importing || loading || saving || saveBlocked" @click="save">{{ t(saving ? 'game.settings.saving' : 'game.settings.save') }}</button>
        </template>
      </footer>
    </div>
  </dialog>
</template>

<style src="@/assets/css/GameEditor.css"></style>
