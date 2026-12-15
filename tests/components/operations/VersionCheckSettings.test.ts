import { expect, test, vi } from 'vitest'
import VersionCheckSettings from '@/components/settings/maintenance/VersionCheckSettings.vue'
import type { ProgramVersions } from '@/desktop/bridge'
import { defaults } from '@/desktop/preferences'
import { mountSurface } from '../support/mount'
import { button, notice, readText } from './dom'
import notesFile from '../../../.version?raw'

type VersionBridge = NonNullable<Window['ssmt4Desktop']>['versionCheck']
type VersionReply = Awaited<ReturnType<VersionBridge>>
// 来源位置来自完整宿主列表，失败镜像也要占一个原始位置。
const fresh: ProgramVersions = { local: '1.0.0', build: '1.0.0-bace014', configuration: '/data/version.toml', recommendedIndex: 1, sources: [
  { name: 'Mirror', release: { error: 'Mirror did not respond' } },
  { name: 'Official', release: { status: 'update', tag: 'v2.0.0' } },
  { name: 'Secondary', release: { status: 'update', tag: 'v3.0.0' } },
] }

async function mountVersions(versionCheck: VersionBridge) {
  return (await mountSurface(VersionCheckSettings, { globals: { ssmt4Desktop: { versionCheck } } })).root
}

test('按宿主推荐展示发布版本，系统浏览器打开原始来源位置', async () => {
  const report = Promise.withResolvers<VersionReply>()
  const versionCheck = vi.fn<VersionBridge>().mockReturnValueOnce(report.promise)
    .mockResolvedValueOnce({ opened: false }).mockResolvedValueOnce({ opened: true })
  const root = await mountVersions(versionCheck)
  // 读取中既没有可信版本，也不允许重复提交检测。
  expect(button(root, '正在读取…').disabled).toBe(true)
  expect(readText(root, '.stat-value')).toEqual(['—', '—'])

  // 首个正式来源的镜像尚未同步，页面不能据此覆盖宿主推荐的更新。
  report.resolve({ report: { ...fresh, recommendedIndex: 3, sources: [
    { name: 'Current', release: { status: 'current', tag: 'v1.0.0' } },
    { name: 'Preview', release: { status: 'prerelease_only', tag: 'v4.0.0-alpha' } },
    ...fresh.sources,
  ] } })
  await vi.waitFor(() => expect(readText(root, '.stat-value')).toEqual(['1.0.0', 'v2.0.0']))
  expect(readText(root, '.stat-desc')).toEqual(['构建：1.0.0-bace014'])
  expect(notice('有新版本')).toBeDefined()
  expect(notice('Mirror did not respond')).toBeUndefined()
  // 打开失败不撤销已知的更新状态，用户可以重新尝试系统浏览器。
  button(root, '前往发布页更新').click()
  await vi.waitFor(() => expect(notice('未能打开系统浏览器')).toBeDefined())
  // 成功回执应重新启用链接按钮，不要求再检测版本。
  button(root, '前往发布页更新').click()
  await vi.waitFor(() => expect(button(root, '前往发布页更新').disabled).toBe(false))
  expect(versionCheck.mock.calls).toEqual([['read'], ['open', 3], ['open', 3]])
})

test('确认无发布和仅有预发布均不是更新，预发布栏保留原标签', async () => {
  const local: ProgramVersions = { ...fresh, recommendedIndex: undefined, sources: [{ name: 'Official' }] }
  const empty: ProgramVersions = { ...local, recommendedIndex: 0, sources: [{ name: 'Mirror', release: { status: 'unavailable' } }] }
  const versionCheck = vi.fn<VersionBridge>().mockResolvedValueOnce({ report: local })
    .mockResolvedValueOnce({ report: empty }).mockResolvedValueOnce({ report: { ...empty, recommendedIndex: 1, sources: [
      ...empty.sources, { name: 'Official', release: { status: 'prerelease_only', tag: 'v1.0.0-alpha' } },
    ] } })
  const root = await mountVersions(versionCheck)
  await vi.waitFor(() => expect(button(root, '检测版本').disabled).toBe(false))

  // 已确认的空列表不是源故障，不提供故障重试或发布页操作。
  button(root, '检测版本').click()
  const noReleases = await vi.waitFor(() => {
    const feedback = notice('该来源尚未发布任何版本。')
    expect(feedback).toBeDefined()
    return feedback!
  })
  expect(readText(noReleases, 'button')).not.toContain('重试')
  expect(readText(root, '.stat-value')).toEqual(['1.0.0', '—'])
  expect(readText(root, 'button')).not.toContain('前往发布页更新')

  // 同版本的 alpha 是已知预发布，不比较为升级或降级，也不标记为最新正式版。
  button(root, '检测版本').click()
  await vi.waitFor(() => expect(notice('暂无正式版，已有预发布 v1.0.0-alpha')).toBeDefined())
  expect(readText(root, '.stat-title')).toEqual(['当前版本', '预发布版本'])
  expect(readText(root, '.stat-value')).toEqual(['1.0.0', 'v1.0.0-alpha'])
  expect(readText(root, 'button')).not.toContain('前往发布页更新')
  expect(notice('有新版本')).toBeUndefined()
  expect(notice('本地版本较新')).toBeUndefined()
})

test('可恢复的发布源错误重试原动作；检查完后无更新时移除发布页按钮', async () => {
  const allFailed = { ...fresh, recommendedIndex: 0, sources: [{ name: 'Mirror', release: { error: 'Source connection failed', operationId: '4-2-a' } }] }
  const current: ProgramVersions = { ...fresh, recommendedIndex: 0, local: 'v2.0.0',
    sources: [{ name: 'Official', release: { status: 'current', tag: 'v2.0.0' } }] }
  const versionCheck = vi.fn<VersionBridge>().mockResolvedValueOnce({ report: allFailed })
    .mockResolvedValueOnce({ report: fresh }).mockResolvedValueOnce(null)
    .mockResolvedValueOnce({ report: current })
  const root = await mountVersions(versionCheck)
  const readError = 'Source connection failed [诊断 4-2-a]'
  await vi.waitFor(() => expect(notice(readError)).toBeDefined())
  // 所有来源都失败时仍保留本地版本，但不能给出可信的最新版本。
  expect(readText(root, '.stat-value')).toEqual(['1.0.0', '—'])
  // 上次操作是读取，而不是在线检测；重试不能擅自切换操作。
  button(notice(readError)!, '重试').click()
  await vi.waitFor(() => expect(button(root, '前往发布页更新').disabled).toBe(false))
  button(root, '检测版本').click()
  const noReply = '无法连接桌面更新服务。'
  await vi.waitFor(() => expect(notice(noReply)).toBeDefined())
  expect(readText(root, '.stat-value')).toEqual(['1.0.0', 'v2.0.0'])
  expect(readText(root, 'button')).not.toContain('前往发布页更新')
  // 无回执时保留旧版本只供查阅，不能按旧发布源重新打开更新链接。
  button(notice(noReply)!, '重试').click()
  // 当前版本与发布版本相等后，系统浏览器入口不再需要。
  await vi.waitFor(() => expect(notice('已是最新版本')).toBeDefined())
  expect(readText(root, '.stat-value')).toEqual(['v2.0.0', 'v2.0.0'])
  expect(readText(root, 'button')).not.toContain('前往发布页更新')
  expect(versionCheck.mock.calls).toEqual([['read'], ['read'], ['check'], ['check']])
})

test('空发布源与宿主拒绝是不同反馈，重试后重新读取版本', async () => {
  const versionCheck = vi.fn<VersionBridge>().mockResolvedValueOnce({ report: { ...fresh, recommendedIndex: undefined, sources: [] } })
    .mockResolvedValueOnce({ error: 'expired cached comparison', errorCode: 'VERSION_CHECK_REQUIRED', operationId: '4-2-a' })
    .mockResolvedValueOnce({}).mockResolvedValueOnce({ report: fresh })
  const root = await mountVersions(versionCheck)
  await vi.waitFor(() => expect(notice('尚未配置程序发布源。')).toBeDefined())
  // 缺少发布源是正常报告；随后收到的过期诊断必须保留宿主编号。
  button(root, '检测版本').click()
  const expired = '请重新检测程序版本。 [诊断 4-2-a]'
  await vi.waitFor(() => expect(notice(expired)).toBeDefined())
  button(notice(expired)!, '重试').click()
  // 空对象不是报告；不能显示检测成功，也不能丢掉上次读取的本地版本。
  const incomplete = '无法连接桌面更新服务。'
  await vi.waitFor(() => expect(notice(incomplete)).toBeDefined())
  expect(readText(root, '.stat-value')).toEqual(['1.0.0', '—'])
  button(notice(incomplete)!, '重试').click()
  await vi.waitFor(() => expect(notice('有新版本')).toBeDefined())
  expect(versionCheck.mock.calls).toEqual([['read'], ['check'], ['check'], ['check']])
})

test('桥接拒绝时保留本地版本与宿主诊断，仍可重新检测', async () => {
  // 传输异常也可能携带结构化诊断，不能把宿主编号换成本地编号。
  const rejection = new Error('native call rejected', { cause: { error: 'window channel closed', operationId: '4-2-b' } })
  const versionCheck = vi.fn<VersionBridge>().mockResolvedValueOnce({ report: fresh })
    .mockRejectedValueOnce(rejection).mockResolvedValueOnce({ report: fresh })
  const root = await mountVersions(versionCheck)
  await vi.waitFor(() => expect(button(root, '前往发布页更新').disabled).toBe(false))
  button(root, '检测版本').click()
  const failed = '无法连接桌面更新服务。 [诊断 4-2-b]'
  await vi.waitFor(() => expect(notice(failed)).toBeDefined())
  expect(readText(root, '.stat-value')).toEqual(['1.0.0', 'v2.0.0'])
  // 即使无法检测远端版本，当前安装的更新说明也仍然可读。
  expect(readText(root, '#version-notes-title')).toEqual(['版本更新说明'])
  expect(readText(root, 'button')).not.toContain('前往发布页更新')
  // 恢复连接之后，以新报告确认发布页入口重新可用。
  button(notice(failed)!, '重试').click()
  await vi.waitFor(() => expect(button(root, '前往发布页更新').disabled).toBe(false))
  expect(versionCheck.mock.calls).toEqual([['read'], ['check'], ['check']])
})

test('工作树版本检测显示本地比较结果，不提供发布页入口', async () => {
  const checkout: ProgramVersions = { ...fresh, configuration: '/checkout/.version',
    worktree: true, recommendedIndex: undefined, sources: [{ name: 'SSMT4-Linux' }] }
  const versionCheck = vi.fn<VersionBridge>().mockResolvedValueOnce({ report: checkout })
    .mockResolvedValueOnce({ report: { ...checkout, recommendedIndex: 0,
      sources: [{ name: 'SSMT4-Linux', release: { tag: '2.0.0', status: 'update' } }],
    } })
  const root = await mountVersions(versionCheck)
  await vi.waitFor(() => expect(button(root, '比较版本').disabled).toBe(false))
  expect(readText(root, '.stat-title')).toEqual(['运行版本', '工作树版本'])
  expect(readText(root, '.stat-value')).toEqual(['1.0.0', '—'])
  button(root, '比较版本').click()
  await vi.waitFor(() => expect(notice('工作树版本比运行版本新')).toBeDefined())
  expect(readText(root, '.stat-value')).toEqual(['1.0.0', '2.0.0'])
  expect(readText(root, 'button')).not.toContain('前往发布页更新')
  expect(versionCheck.mock.calls).toEqual([['read'], ['check']])
})

test('明确开启开发版后才在线检查；切回时撤销旧发布页，不自动联网', async () => {
  const checkout: ProgramVersions = { ...fresh, worktree: true, recommendedIndex: undefined, sources: [{ name: 'Local' }] }
  const set = vi.fn(async (_key: string, includePrereleases: boolean) => ({ ...defaults, includePrereleases }))
  const opened = Promise.withResolvers<VersionReply>()
  const versionCheck = vi.fn<VersionBridge>().mockImplementation(async action => action === 'check-preview'
    ? { report: { ...checkout, recommendedIndex: 1, includePrereleases: true, sources: [
      { name: 'Mirror', release: { status: 'current', tag: 'v1.0.0' } },
      { name: 'Official', release: { status: 'update', tag: 'v1.1.0-rc.2', prerelease: true } },
    ] } } : action === 'open' ? opened.promise : { report: checkout })
  const { root } = await mountSurface(VersionCheckSettings, { globals: {
    ssmt4Desktop: { versionCheck }, ssmt4Preferences: { set },
  } })
  const toggle = root.querySelector<HTMLInputElement>('#include-prereleases')!
  await vi.waitFor(() => expect(button(root, '比较版本').disabled).toBe(false))
  expect(toggle.checked).toBe(false)
  // 切换通道授权下次检查，不等于授权现在立即联网。
  toggle.click()
  await vi.waitFor(() => expect(button(root, '检测正式版和开发版').disabled).toBe(false))
  expect(set).toHaveBeenCalledWith('includePrereleases', true)
  expect(versionCheck.mock.calls).toEqual([['read'], ['read']])
  button(root, '检测正式版和开发版').click()
  await vi.waitFor(() => expect(notice('有新的开发版：v1.1.0-rc.2')).toBeDefined())
  expect(readText(root, '.stat-title')).toEqual(['工作树版本', '预发布版本'])
  expect(readText(root, '.stat-value')).toEqual(['1.0.0', 'v1.1.0-rc.2'])
  button(root, '前往发布页更新').click()
  await vi.waitFor(() => expect(toggle.disabled).toBe(true))
  opened.resolve({ opened: true })
  // 打开发行页的回执已交付后才允许切换，旧来源的按钮不得留在新通道。
  await vi.waitFor(() => expect(toggle.disabled).toBe(false))
  toggle.click()
  await vi.waitFor(() => expect(button(root, '比较版本').disabled).toBe(false))
  expect(readText(root, 'button')).not.toContain('前往发布页更新')
  expect(versionCheck.mock.calls).toEqual([['read'], ['read'], ['check-preview'], ['open', 1], ['read']])
})

test('网页无法检测远端版本，仍可离线阅读随应用提供的三类更新说明', async () => {
  const { root } = await mountSurface(VersionCheckSettings)
  const { added, fixed, removed } = JSON.parse(notesFile)
  const section = root.querySelector('[aria-labelledby="version-notes-title"]')!
  expect(readText(section, 'h4')).toEqual(['新增', '修复', '移除'])
  expect([...section.querySelectorAll('ul')].map(list => readText(list, 'li'))).toEqual([added, fixed, removed])
  // 没有桌面进程时，显示说明不应同时启用在线检测操作。
  expect(root.querySelector('button')).toBeNull()
  expect(notice('请在桌面应用中使用运维功能。')).toBeDefined()
})
