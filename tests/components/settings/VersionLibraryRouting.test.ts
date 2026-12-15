import { expect, test, vi } from 'vitest'
import SettingsView from '@/views/SettingsView.vue'
import { mountSurface } from '../support/mount'
import { protonBridge } from './protonFixtures'
import { t } from './fixtures'

// 公共库标识可与设置页标识同名。旧深链接仍应从持久类别进入对应库。
vi.mock('@/features/runtime/versionLibraries', () => {
  const library = {
    id: 'general', label: 'Custom runtime', navigation: 'settings.navigation.proton', storage: 'proton', actions: ['local'],
  }
  return {
    versionLibraries: [library],
    versionLibrary: (id: string) => id === library.id ? library : undefined,
    versionLibraryForStorage: (storage: string) => storage === library.storage ? library : undefined,
  }
})

test('设置页避免公共组件标识冲突并保留旧版链接', async () => {
  const versions = protonBridge()
  const { root, router } = await mountSurface(SettingsView, {
    path: '/settings?section=general', globals: { ssmt4Desktop: { versions } },
  })
  // 通用设置依然打开自身页面，无须访问版本库。
  await vi.waitFor(() => expect(root.querySelector('.settings__content')?.textContent).toContain(t('settings.navigation.generalSettings')))
  expect(versions.local).not.toHaveBeenCalled()

  await router.push('/settings?section=proton')
  await vi.waitFor(() => expect(versions.local).toHaveBeenCalledExactlyOnceWith('general'))
  // 旧路由到达声明的新身份；声明仅启用本地列表。
  expect(root.textContent).toContain(t('proton.manager.title', { kind: 'Custom runtime' }))
  expect(versions.remote).not.toHaveBeenCalled()
  expect(root.querySelector('.toolbar')?.textContent).not.toContain(t('proton.manager.import'))

  // 新的查询字段选择组件，允许使用与设置页相同的公共标识。
  await router.push('/settings?section=general')
  await vi.waitFor(() => expect(root.textContent).not.toContain('Custom runtime'))
  await router.push('/settings?component=general')
  await vi.waitFor(() => expect(versions.local).toHaveBeenCalledTimes(2))
  expect(versions.local).toHaveBeenLastCalledWith('general')
})
