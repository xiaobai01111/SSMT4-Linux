<script setup lang="ts">
import 'daisyui/components/toggle.css'
import GameEditorSection from '@/components/games/profile/GameEditorSection.vue'
import GameRuntimeField from '@/components/games/profile/GameRuntimeField.vue'
import { runtimePaths } from '@/features/games/launch'
import type { GameRuntime } from '@/features/games/runtime'
import { matchesRuntime, runtimeForm, runtimeValue, setRuntimeValue } from '@/features/games/runtimeForm'

const t = useUiText()
const runtime = defineModel<GameRuntime>({ required: true })
const { form, error } = runtimeForm

// 每个持续生效的警告只挂载一次，改变无关字段不会重复记录到日志。
for (const item of form?.warnings ?? []) {
  useFeedbackNotice(() => matchesRuntime(runtime.value, item.when)
    ? { type: 'warning', title: t(item.title), text: t(item.text) } : undefined)
}

function changeToggle(path: string, event: Event) {
  setRuntimeValue(runtime.value, path, (event.currentTarget as HTMLInputElement).checked)
}
</script>

<template>
  <div v-if="form">
    <fieldset v-for="(panel, index) in form.panels" :key="index" class="runtime-panel" :class="{ 'advanced-runtime': panel.group }"
      :disabled="!matchesRuntime(runtime, panel.enableWhen)" :inert="!matchesRuntime(runtime, panel.enableWhen)">
      <template v-for="section in panel.sections" :key="section.title">
        <GameEditorSection v-if="matchesRuntime(runtime, section.when)" :title="t(section.title)" :group="panel.group">
          <div class="editor-fields">
            <template v-for="field in section.fields" :key="field.path">
              <GameRuntimeField v-if="matchesRuntime(runtime, field.when)" :runtime="runtime" :field="field" />
            </template>
            <fieldset v-for="(group, key) in section.switches" :key="key" class="switch-group" :class="{ 'editor-wide': group.wide }">
              <legend v-if="group.title">{{ t(group.title) }}</legend>
              <div class="switch-list">
                <template v-for="item in group.items" :key="item.path">
                  <label v-if="matchesRuntime(runtime, item.when)">
                    {{ t(item.label) }}<input :checked="runtimeValue(runtime, item.path) === true" type="checkbox"
                      class="toggle toggle-sm" @change="changeToggle(item.path, $event)" />
                  </label>
                </template>
              </div>
            </fieldset>
          </div>
          <template v-for="note in section.notes" :key="note.text">
            <p v-if="matchesRuntime(runtime, note.when)" class="editor-help">{{ t(note.text) }}</p>
          </template>
        </GameEditorSection>
      </template>
    </fieldset>
    <p class="editor-help">{{ t(form.footer) }}</p>
  </div>
  <p v-else role="alert">{{ t('game.profile.readFailed') }} Runtime/{{ runtimePaths.gameRuntimeForm }} · {{ error }}</p>
</template>

<style scoped>
.runtime-panel { min-width: 0; margin: 0; padding: 0; border: 0; }
.runtime-panel:disabled { opacity: 0.65; }
.switch-group { min-width: 0; margin: .3rem 0 0; padding: 0; border: 0; }
.switch-group legend { margin-bottom: .3rem; color: var(--book-muted); font-size: .76rem; }
.switch-list { display: grid; align-content: start; }
.switch-list label { display: flex; justify-content: space-between; align-items: center; gap: .5rem; padding-block: .45rem; border-top: 1px solid var(--book-rule); font-size: .82rem; }
.switch-list input { margin: 0; flex: none; }
.switch-list input:checked { color: var(--book-mark); }
</style>
