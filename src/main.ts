import './assets/css/main.css'
import { usePreferencesStore } from './stores/preferences'
import { checkBrowserStorage } from './features/storage/browser.ts'

const appTitle = 'SSMT4-Linux'
const appPlugin = defineNuxtPlugin(async () => {
  const preferences = usePreferencesStore()
  const recovery = useState<boolean>('metadata-recovery', () => false)
  useHead({
    htmlAttrs: { lang: () => preferences.values.language, 'data-theme': () => preferences.values.theme },
    // 有页面标题时附上应用名，空标题或同名标题统一显示一次应用名。
    titleTemplate: title => title && title !== appTitle ? `${title} · ${appTitle}` : appTitle,
  })
  // 首次渲染前恢复偏好，跨路由共用同一份状态。
  if (import.meta.client) {
    recovery.value = window.ssmt4Desktop?.recovery === true
    if (!recovery.value) {
      // 失联也不能让业务页面按照空档案继续挂载。
      recovery.value = await checkBrowserStorage('start').then(result => result?.mode === 'recovery', () => true)
    }
    if (!recovery.value) await preferences.update()
  }
})

//noinspection JSUnusedGlobalSymbols
export default appPlugin
