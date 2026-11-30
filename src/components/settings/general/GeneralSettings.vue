<script setup lang="ts">
import DesktopBehavior from '@/components/settings/general/DesktopBehavior.vue'
import GithubTokenSettings from '@/components/settings/general/GithubTokenSettings.vue'
import StorageSettings from '@/components/settings/general/StorageSettings.vue'
import SettingsForm from '@/components/settings/shared/SettingsForm.vue'
import AppearanceGroup from '@/components/settings/shared/AppearanceGroup.vue'
import AppIcon from '@/components/icons/AppIcon.vue'
import { usePreferencesStore, type Language } from '@/stores/preferences'

const preferences = usePreferencesStore()
const t = useUiText()
const language = computed({
  get: () => preferences.values.language,
  set: (value: Language) => { void preferences.update(['language', value]) },
})
const themes = [
  { value: 'dark', label: 'settings.general.themeDark', icon: 'moon' },
  { value: 'light', label: 'settings.general.themeLight', icon: 'sun' },
  { value: 'system', label: 'settings.general.themeSystem', icon: 'monitor' },
] as const
</script>

<template>
  <SettingsForm :title="t('settings.general.title')">
    <AppearanceGroup :title="t('settings.general.interface')">
      <div class="appearance-controls">
        <div class="setting-card" role="group" aria-labelledby="theme-label">
          <p id="theme-label" class="setting-label">{{ t('settings.general.theme') }}</p>
          <div class="theme-options">
            <label v-for="theme in themes" :key="theme.value" class="theme-option">
              <input
                type="radio" name="theme" :value="theme.value"
                :checked="preferences.values.theme === theme.value" :disabled="preferences.busy"
                @change="preferences.update(['theme', theme.value])"
              />
              <span><AppIcon :name="theme.icon" />{{ t(theme.label) }}</span>
            </label>
          </div>
        </div>
        <div class="setting-card">
          <label for="display-language" class="setting-label">{{ t('settings.general.language') }}</label>
          <select id="display-language" v-model="language" :disabled="preferences.busy">
            <option value="zh-CN" lang="zh-CN">{{ t('settings.general.languageZhCn') }}</option>
            <option value="en" lang="en">{{ t('settings.general.languageEn') }}</option>
          </select>
        </div>
      </div>
    </AppearanceGroup>
    <GithubTokenSettings />
    <StorageSettings />
    <DesktopBehavior />
  </SettingsForm>
</template>

<style scoped>
.appearance-controls {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 19rem), 1fr));
  gap: 0.75rem;
}

.setting-card {
  display: grid;
  align-content: start;
  gap: 0.625rem;
  min-inline-size: 0;
  padding-block: 0.75rem;

}

.setting-label {
  margin: 0;
  font-size: 0.9375rem;
  font-weight: 600;
}

select {
  inline-size: 100%;
  min-inline-size: 0;
  padding: 0.5rem 0.625rem;
  border: 1px solid var(--surface-border);
  border-radius: 0.5rem;
  background: var(--canvas);
  color: var(--text);
  font-size: 0.875rem;
}

.theme-options {
  display: flex;
  flex-wrap: wrap;
  gap: 0.375rem;
}

.theme-option {
  position: relative;
  flex: 1 0 auto;
  cursor: pointer;
}

.theme-option input {
  position: absolute;
  inline-size: 1px;
  block-size: 1px;
  opacity: 0;
}

.theme-option span {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 0.375rem;
  padding: 0.5rem;
  border: 1px solid var(--surface-border);
  border-radius: 0.5rem;
  color: var(--muted);
  font-size: 0.875rem;
}

.theme-option svg {
  inline-size: 1rem;
}

.theme-option:hover span {
  background: var(--hover);
}

.theme-option input:checked + span {
  border-color: var(--focus);
  background: var(--selected);
  color: var(--focus);
}

.theme-option input:focus-visible + span {
  outline: 2px solid var(--focus);
  outline-offset: 2px;
}

</style>
