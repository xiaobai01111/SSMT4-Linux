import './assets/css/main.css'
import { usePreferencesStore } from './stores/preferences'

const appTitle = 'SSMT4-Linux'
const appPlugin = defineNuxtPlugin(async () => {
  const preferences = usePreferencesStore()
  useHead({
    htmlAttrs: { lang: () => preferences.values.language, 'data-theme': () => preferences.values.theme },
    // 有页面标题时附上应用名，空标题或同名标题统一显示一次应用名。
    titleTemplate: title => title && title !== appTitle ? `${title} · ${appTitle}` : appTitle,
  })
  // 首次渲染前恢复偏好，跨路由共用同一份状态。
  if (import.meta.client) {
    await preferences.update()
  }
})

//noinspection JSUnusedGlobalSymbols
export default appPlugin
