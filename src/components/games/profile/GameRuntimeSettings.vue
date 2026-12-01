<script setup lang="ts">
import 'daisyui/components/toggle.css'
import GameEditorSection from '@/components/games/profile/GameEditorSection.vue'
import GamePathInput from '@/components/games/GamePathInput.vue'
import GameRuntimeVersion from '@/components/games/profile/GameRuntimeVersion.vue'
import type { GameRuntime } from '@/features/games/runtime'

const t = useUiText()
const runtime = defineModel<GameRuntime>({ required: true })
const native = computed(() => runtime.value.mode === 'native')
const wineD3d = computed(() => runtime.value.dxvk.version === 'disabled')
const d3d12Disabled = computed(() => wineD3d.value || runtime.value.proton.disableD3d12)
useFeedbackNotice(() => !native.value && !runtime.value.proton.pressureVessel ? {
  type: 'warning', title: t('game.runtime.protonAdvanced'),
  text: t('game.runtime.hostLibrariesWarning'),
} : undefined)
const components = { dxvk: 'game.runtime.dxvkVersion', vkd3d: 'game.runtime.vkd3dVersion' } as const
const languages = { system: 'game.runtime.followSystem', 'zh-CN': 'game.runtime.langChineseSimplified', 'zh-TW': 'game.runtime.langChineseTraditional', en: 'game.runtime.langEnglish', ja: 'game.runtime.langJapanese' }
const hudPresets = { '': 'game.runtime.hudDefault', version: 'game.runtime.hudVersion', fps: 'game.runtime.hudFps', 'version,fps': 'game.runtime.hudVersionFps', full: 'game.runtime.hudFull' }
const debugLevels = { warn: 'game.runtime.debugWarning', err: 'game.runtime.debugError', fixme: 'game.runtime.debugFixme', trace: 'game.runtime.debugTrace' }
const protonSwitches = {
  log: 'game.runtime.protonLog', esync: 'game.runtime.esync', fsync: 'game.runtime.fsync', gameMode: 'game.runtime.gameMode',
  pressureVessel: 'game.runtime.pressureVessel', disableD3d12: 'game.runtime.disableD3d12', gstreamer: 'game.runtime.gstreamer',
  mangoHud: 'game.runtime.mangoHud', disableSteamOverlay: 'game.runtime.disableSteamOverlay', gamescopeFullscreen: 'game.runtime.gamescopeFullscreen',
} as const
const dxvkGroups = [
  { title: 'game.runtime.compilationAndCache', switches: { async: 'game.runtime.asyncShaders', gplAsyncCache: 'game.runtime.gplAsyncCache', shaderCache: 'game.runtime.shaderCache', stateCache: 'game.runtime.stateCache' } },
  { title: 'game.runtime.displayAndDriver', switches: { disableGpuFilter: 'game.runtime.disableGpuFilter', nvapi: 'game.runtime.nvapi', dlss: 'game.runtime.dlss', hdr: 'game.runtime.hdr' } },
] as const

// 数字框清空时 valueAsNumber 为 NaN；草稿中的零值既可导出，也能通过导入的类型检查。
function nonNegativeNumber(event: Event) {
  const value = (event.currentTarget as HTMLInputElement).valueAsNumber
  return Number.isFinite(value) ? Math.max(0, value) : 0
}
</script>

<template>
  <div>
    <GameEditorSection :title="t('game.settings.runtimeTab')">
      <div class="editor-fields">
        <label class="editor-field">{{ t('game.runtime.mode') }}
          <select v-model="runtime.mode" class="select select-sm">
            <option value="proton">Proton</option><option value="native">{{ t('game.runtime.native') }}</option>
          </select>
        </label>
        <label class="editor-field">{{ t('game.runtime.steamAppId') }}
          <input v-model="runtime.steamAppId" class="input input-sm technical" inputmode="numeric" dir="ltr" :placeholder="t('game.runtime.unspecified')" />
        </label>
      </div>
      <p v-if="native" class="editor-help">{{ t('game.runtime.nativeHint') }}</p>
    </GameEditorSection>

    <GameEditorSection v-if="!native" :title="t('game.runtime.compatibilityVersions')">
      <div class="editor-fields">
        <GameRuntimeVersion v-model="runtime.proton.version" kind="proton" :label="t('game.runtime.selectProton')"
          :class="{ 'editor-wide': runtime.proton.version !== 'custom' }" />
        <GamePathInput v-if="runtime.proton.version === 'custom'" v-model="runtime.proton.directory"
          kind="directory" :label="t('game.runtime.protonDirectory')" placeholder="/path/to/proton-directory" />
        <GameRuntimeVersion v-for="(label, component) in components" :key="component"
          v-model="runtime[component].version" :kind="component" :label="t(label)" :disabled="component === 'vkd3d' && d3d12Disabled">
          <label v-if="component === 'dxvk' && runtime.dxvk.version === 'auto'" class="editor-check">
            <input v-model="runtime.installDxvk" type="checkbox" class="checkbox checkbox-sm" />{{ t('game.runtime.autoDxvk') }}
          </label>
          <label v-if="component === 'vkd3d' && !d3d12Disabled && runtime.vkd3d.version === 'auto'" class="editor-check">
            <input v-model="runtime.installVkd3d" type="checkbox" class="checkbox checkbox-sm" />{{ t('game.runtime.autoVkd3d') }}
          </label>
        </GameRuntimeVersion>
      </div>
      <p v-if="wineD3d" class="editor-help">{{ t('game.runtime.wineD3dHint') }}</p>
    </GameEditorSection>

    <fieldset class="advanced-runtime" :disabled="native" :inert="native">
      <GameEditorSection group="compatibility-advanced" :title="t('game.runtime.protonAdvanced')">
        <div class="editor-fields">
          <label class="editor-field">{{ t('game.runtime.windowsVersion') }}
            <select v-model="runtime.proton.windows" class="select select-sm">
              <option v-for="version in ['7', '10', '11']" :key="version" :value="version">{{ t('game.runtime.windowsOption', { version }) }}</option>
            </select>
          </label>
          <label class="editor-field">{{ t('game.runtime.language') }}
            <select v-model="runtime.proton.language" class="select select-sm">
              <option v-for="(text, key) in languages" :key="key" :value="key">{{ t(text) }}</option>
            </select>
          </label>
          <label class="editor-field">{{ t('game.runtime.dllOverrides') }}
            <input v-model="runtime.proton.dllOverrides" class="input input-sm technical" dir="ltr" placeholder="d3dcompiler_47=n,b" />
          </label>
          <label class="editor-field">WINEDEBUG
            <input v-model="runtime.proton.wineDebug" class="input input-sm technical" dir="ltr" placeholder="+seh,+loaddll" />
          </label>
          <GamePathInput v-model="runtime.proton.registryFile" class="editor-wide" kind="file" :label="t('game.runtime.registryFile')" placeholder="game.reg" />
          <label class="editor-field">{{ t('game.runtime.gamescopeResolution') }}
            <input v-model="runtime.proton.gamescopeResolution" class="input input-sm technical" dir="ltr" placeholder="1920x1080" />
          </label>
          <label class="editor-field">{{ t('game.runtime.gamescopeRefresh') }}
            <input :value="runtime.proton.gamescopeRefresh" type="number" min="0" step="any" class="input input-sm technical"
              @input="runtime.proton.gamescopeRefresh = nonNegativeNumber($event)" />
          </label>
          <div class="switch-list editor-wide">
            <label v-for="(label, key) in protonSwitches" :key="key">
              {{ t(label) }}<input v-model="runtime.proton[key]" type="checkbox" class="toggle toggle-sm" />
            </label>
          </div>
        </div>
        <p class="editor-help">{{ t('game.runtime.gstreamerHint') }}</p>
      </GameEditorSection>

      <GameEditorSection v-if="!wineD3d" group="compatibility-advanced" :title="t('game.runtime.dxvkAdvanced')">
        <div class="editor-fields">
          <label class="editor-field">DXVK_HUD
            <select v-model="runtime.dxvk.hud" class="select select-sm">
              <!-- 旧档的任意 HUD 字符串不因打开或保存其他设置而丢失。 -->
              <option v-if="!Object.hasOwn(hudPresets, runtime.dxvk.hud)" :value="runtime.dxvk.hud" disabled>{{ t('game.runtime.legacyCustom') }}</option>
              <option v-for="(label, value) in hudPresets" :key="value" :value="value">{{ t(label) }}</option>
            </select>
          </label>
          <label class="editor-field">{{ t('game.runtime.maxFps') }}
            <input :value="runtime.dxvk.maxFps" type="number" min="0" step="1" class="input input-sm technical"
              @input="runtime.dxvk.maxFps = nonNegativeNumber($event)" />
          </label>
          <GamePathInput v-model="runtime.dxvk.configFile" class="editor-wide" kind="file" :label="t('game.runtime.dxvkConfigFile')" placeholder="dxvk.conf" />
          <label class="editor-field editor-wide">{{ t('game.runtime.vsync') }}
            <select v-model="runtime.dxvk.vsync" class="select select-sm">
              <option value="game">{{ t('game.runtime.followGame') }}</option><option value="on">{{ t('game.runtime.forceOn') }}</option>
              <option value="off">{{ t('game.runtime.forceOff') }}</option>
            </select>
          </label>
          <fieldset v-for="group in dxvkGroups" :key="group.title" class="switch-group">
            <legend>{{ t(group.title) }}</legend>
            <div class="switch-list">
              <label v-for="(label, key) in group.switches" :key="key">
                {{ t(label) }}<input v-model="runtime.dxvk[key]" type="checkbox" class="toggle toggle-sm" />
              </label>
            </div>
          </fieldset>
        </div>
        <p class="editor-help">{{ t('game.runtime.componentSupport') }}</p>
        <p class="editor-help">{{ t('game.runtime.gpuFilterHint') }}</p>
      </GameEditorSection>

      <GameEditorSection v-if="!d3d12Disabled && runtime.vkd3d.version !== 'disabled'"
        group="compatibility-advanced" :title="t('game.runtime.vkd3dAdvanced')">
        <div class="editor-fields">
          <label class="editor-field">VKD3D_CONFIG
            <input v-model="runtime.vkd3d.config" class="input input-sm technical" dir="ltr" />
          </label>
          <label class="editor-field">{{ t('game.runtime.debugLevel') }}
            <select v-model="runtime.vkd3d.debug" class="select select-sm">
              <option value="off">{{ t('game.runtime.debugOff') }}</option>
              <option v-for="(label, level) in debugLevels" :key="level" :value="level">{{ t(label) }}</option>
            </select>
          </label>
          <label class="editor-field">DXR
            <select v-model="runtime.vkd3d.dxr" class="select select-sm">
              <option value="auto">{{ t('game.runtime.auto') }}</option><option value="on">{{ t('game.runtime.forceOn') }}</option>
              <option value="off">{{ t('game.runtime.forceOff') }}</option>
            </select>
          </label>
          <label class="editor-field">{{ t('game.runtime.d3dFeatureLevel') }}
            <select v-model="runtime.vkd3d.featureLevel" class="select select-sm">
              <option value="auto">{{ t('game.runtime.auto') }}</option>
              <option v-for="level in ['12_0', '12_1', '12_2']" :key="level">{{ level }}</option>
            </select>
          </label>
          <label class="editor-check">
            <input v-model="runtime.vkd3d.shaderCache" type="checkbox" class="checkbox checkbox-sm" />{{ t('game.runtime.shaderCache') }}
          </label>
          <label class="editor-check">
            <input v-model="runtime.vkd3d.forceDx12" type="checkbox" class="checkbox checkbox-sm" />{{ t('game.runtime.forceDx12') }}
          </label>
        </div>
      </GameEditorSection>
    </fieldset>
    <p class="editor-help">{{ t('game.runtime.nextLaunchHint') }}</p>
  </div>
</template>

<style scoped>
.advanced-runtime { min-width: 0; margin: 0; padding: 0; border: 0; }
.advanced-runtime:disabled { opacity: 0.65; }
.switch-group { min-width: 0; margin: .3rem 0 0; padding: 0; border: 0; }
.switch-group legend { margin-bottom: .3rem; color: var(--book-muted); font-size: .76rem; }
.switch-list { display: grid; align-content: start; }
.switch-list label { display: flex; justify-content: space-between; align-items: center; gap: .5rem; padding-block: .45rem; border-top: 1px solid var(--book-rule); font-size: .82rem; }
.switch-list input { margin: 0; flex: none; }
.switch-list input:checked { color: var(--book-mark); }
</style>
