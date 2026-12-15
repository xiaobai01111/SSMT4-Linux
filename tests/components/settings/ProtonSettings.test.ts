import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { ProtonFamily, ProtonReply } from '@/desktop/bridge'
import SettingsView from '@/views/SettingsView.vue'
import { mountSurface } from '../support/mount'
import { button, enter, failure, notice, t } from './fixtures'
import { family, ge, installed, library, mountVersions, older, protonBridge } from './protonFixtures'

test('远程故障不隐藏本地库；重试后按新快照恢复并尊重全部收起', async () => {
  // 远程请求悬挂到首次渲染，区分正在加载和真正为空的结果。
  const remote = Promise.withResolvers<ProtonReply<ProtonFamily[]>>()
  const proton = protonBridge()
  proton.remote.mockReturnValueOnce(remote.promise)
  proton.local.mockResolvedValue({ value: { ...library(), warnings: ['扫描发现一条旧收据'] } })
  const { root } = await mountVersions({ versions: proton })
  expect(root.querySelector('[role="status"]')?.textContent).toContain(t('proton.loading'))
  expect(button(root, 'proton.loading').disabled).toBe(true)
  remote.resolve(failure('远程目录不可读'))
  // 下载来源不可用时仍有本地扫描回执和警告，而不是伪造“暂无版本”。
  await notice('扫描发现一条旧收据')
  const error = await notice('远程目录不可读')
  expect(root.textContent).not.toContain(t('proton.manager.noVersions', { kind: 'Proton' }))
  expect(root.textContent).toContain('/library')
  // 通知提供强制刷新，重试不是重新挂载整个设置页。
  button(error, 'proton.retry').click()
  const panel = await vi.waitFor(() => family(root, ge.name))
  expect(panel.open).toBe(true)
  expect(panel.textContent).toContain(t('proton.family.noLocal'))
  expect(proton.remote.mock.calls).toEqual([['proton', false], ['proton', true]])

  // 用户手动全部收起区别于首次默认展开；刷新后不能反悔。
  panel.querySelector('summary')!.click()
  await nextTick()
  expect(panel.open).toBe(false)
  button(root, 'proton.manager.refresh').click()
  await vi.waitFor(() => expect(button(root, 'proton.manager.refresh').disabled).toBe(false))
  expect(proton.remote).toHaveBeenLastCalledWith('proton', true)
  expect(panel.open).toBe(false)
})

test('已有目录可导入并选中实际路径，只能移除登记而不能卸载', async () => {
  // 与受管安装使用相同名称和附件 ID，确保按目录而非显示名选择。
  const imported = { ...installed(), path: '/steam/tools/custom', source: 'manual', managed: false, canRemove: false, imported: true, familyId: null }
  const proton = protonBridge()
  proton.importInstalled.mockResolvedValueOnce({ value: { path: imported.path, added: true } })
    .mockResolvedValueOnce({ value: { path: imported.path, added: false } })
  const { root } = await mountVersions({ versions: proton })
  await vi.waitFor(() => expect(root.querySelector('details[open]')).not.toBeNull())
  proton.local.mockResolvedValue({ value: library(installed(), imported) })
  button(root, 'proton.manager.import').click()
  const name = t('proton.family.otherLocal')
  const panel = await vi.waitFor(() => family(root, name))
  const local = panel.querySelector('select')!
  // 导入不会把外部目录认作受管附件；打开其分组并按路径回填选择。
  expect(panel.open).toBe(true)
  // 焦点等待动画结束后才移动，不能落到已经折叠的发行版。
  await vi.waitFor(() => expect(document.activeElement).toBe(local))
  expect(local.value).toBe(imported.path)
  expect(panel.textContent).toContain(t('proton.family.imported'))
  expect(panel.querySelector('button[aria-haspopup="dialog"]')).toBeNull()
  await vi.waitFor(() => expect(document.body.textContent).toContain(t('proton.manager.imported')))
  // 第二次导入表示已登记，不重复目录项，也不显示新的成功提示。
  button(root, 'proton.manager.import').click()
  await vi.waitFor(() => expect(document.body.textContent).toContain(t('proton.manager.alreadyImported')))
  // 删除登记只交给忘记路径接口；不得转用卸载附件接口。
  proton.local.mockResolvedValue({ value: library(installed()) })
  button(panel, 'proton.family.forget').click()
  await vi.waitFor(() => expect(panel.isConnected).toBe(false))
  expect(proton.forget).toHaveBeenCalledExactlyOnceWith('proton', imported.path)
  expect(proton.remove).not.toHaveBeenCalled()
})

// 两个入口复用同一管理组件，真实路由必须重新选择各自的 IPC 类别。
test('图形库深链接分离 DXVK 和 VKD3D；源码不可排队，来源故障支持重试', async () => {
  const dxvk = protonBridge(), vkd3d = protonBridge(), proton = protonBridge()
  const failedSource = '源码目录服务离线'
  const source = { ...ge, id: 'dxvk-upstream', name: 'DXVK upstream', installable: false,
    error: failedSource, versions: [], releaseActions: { 'dxvk-upstream.1.1': 'blocked' as const }, fetchedAt: 1767225600 }
  const release = { ...older, id: 'dxvk-upstream.1.1', published: '', arch: '', size: 0 }
  dxvk.remote.mockResolvedValueOnce({ value: [source] }).mockResolvedValueOnce({ value: [{ ...source, error: null, versions: [release] }] })
  dxvk.local.mockResolvedValue({ value: library() })
  vkd3d.remote.mockResolvedValue({ value: [] })
  // 空的 VKD3D 库用来区分源不可用与已成功读取、但没有发行版。
  vkd3d.local.mockResolvedValue({ value: library() })
  const categories = { proton, dxvk, vkd3d }
  const versions = {
    remote: (kind: keyof typeof categories, force?: boolean) => categories[kind].remote(kind, force),
    local: (kind: keyof typeof categories) => categories[kind].local(kind),
  }
  const { root, router } = await mountSurface(SettingsView, {
    path: '/settings?section=dxvk', globals: { ssmt4Desktop: { versions } },
  })
  const error = await notice(failedSource)
  expect(root.querySelector('.settings__content')?.textContent).toContain(t('proton.manager.title', { kind: 'DXVK' }))
  button(error, 'proton.retry').click()
  const panel = family(root, source.name)
  const remote = panel.querySelectorAll('select')[1]!
  await vi.waitFor(() => expect(remote.disabled).toBe(false))
  await enter(remote, release.id)
  // 有可选的远程标签不表示可以安装；没有发布日期也不应制造日期。
  expect(panel.textContent).toContain(t('proton.family.sourceOnly'))
  expect(panel.textContent).toContain(t('proton.family.unknownDate'))
  expect(panel.querySelector('time')).toBeNull()
  expect(button(panel, 'proton.family.download').disabled).toBe(true)
  expect(dxvk.remote.mock.calls).toEqual([['dxvk', false], ['dxvk', true]])

  await router.push('/settings?section=vkd3d')
  await vi.waitFor(() => expect(root.textContent).toContain(t('proton.manager.noVersions', { kind: 'VKD3D' })))
  expect(vkd3d.remote).toHaveBeenCalledExactlyOnceWith('vkd3d', false)
  expect(proton.remote).not.toHaveBeenCalled()
  expect(root.querySelector('.toolbar')?.textContent).not.toContain(t('proton.manager.import'))
})

test('网页预览不尝试原生版本管理，也不显示会失败的操作', async () => {
  // 无宿主时没有可调用版本接口，空清单文案会误导用户。
  const { root } = await mountVersions(undefined, 'vkd3d')
  await notice(t('proton.manager.desktopOnly', { kind: 'VKD3D' }))
  expect(root.querySelector('.toolbar')).toBeNull()
  expect(root.textContent).not.toContain(t('proton.manager.noVersions', { kind: 'VKD3D' }))
})
