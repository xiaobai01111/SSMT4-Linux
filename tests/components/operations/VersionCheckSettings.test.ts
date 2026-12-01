import { expect, test, vi } from 'vitest'
import VersionCheckSettings from '@/components/settings/maintenance/VersionCheckSettings.vue'
import type { ProgramVersions } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, notice, readText } from './dom'

type VersionBridge = NonNullable<Window['ssmt4Desktop']>['versionCheck']
type VersionReply = Awaited<ReturnType<VersionBridge>>
// 来源位置来自完整宿主列表，失败镜像也要占一个原始位置。
const fresh: ProgramVersions = { local: 'v1.0.0', configuration: '/data/version.toml', sources: [
  { name: 'Mirror', release: { error: 'Mirror did not respond' } },
  { name: 'Official', release: { status: 'update', tag: 'v2.0.0' } },
  { name: 'Secondary', release: { status: 'update', tag: 'v3.0.0' } },
] }

async function mountVersions(versionCheck: VersionBridge) {
  return (await mountSurface(VersionCheckSettings, { globals: { ssmt4Desktop: { versionCheck } } })).root
}

test('优先展示首个确定的发布版本，系统浏览器打开原始来源位置', async () => {
  const report = Promise.withResolvers<VersionReply>()
  const versionCheck = vi.fn<VersionBridge>().mockReturnValueOnce(report.promise)
    .mockResolvedValueOnce({ opened: false }).mockResolvedValueOnce({ opened: true })
  const root = await mountVersions(versionCheck)
  // 读取中既没有可信版本，也不允许重复提交检测。
  expect(button(root, '正在读取…').disabled).toBe(true)
  expect(readText(root, '.stat-value')).toEqual(['—', '—'])

  // 第一个镜像坏了也不能误用第三个结果或将筛选后的索引交还宿主。
  report.resolve({ report: fresh })
  await vi.waitFor(() => expect(readText(root, '.stat-value')).toEqual(['v1.0.0', 'v2.0.0']))
  expect(notice('有新版本')).toBeDefined()
  expect(notice('Mirror did not respond')).toBeUndefined()
  // 打开失败不撤销已知的更新状态，用户可以重新尝试系统浏览器。
  button(root, '前往发布页更新').click()
  await vi.waitFor(() => expect(notice('未能打开系统浏览器')).toBeDefined())
  // 成功回执应重新启用链接按钮，不要求再检测版本。
  button(root, '前往发布页更新').click()
  await vi.waitFor(() => expect(button(root, '前往发布页更新').disabled).toBe(false))
  expect(versionCheck.mock.calls).toEqual([['read'], ['open', 1], ['open', 1]])
})

test('可恢复的发布源错误重试原动作；检查完后无更新时移除发布页按钮', async () => {
  const allFailed = { ...fresh, sources: [{ name: 'Mirror', release: { error: 'Source connection failed' } }] }
  const current: ProgramVersions = { ...fresh, local: 'v2.0.0',
    sources: [{ name: 'Official', release: { status: 'current', tag: 'v2.0.0' } }] }
  const versionCheck = vi.fn<VersionBridge>().mockResolvedValueOnce({ report: allFailed })
    .mockResolvedValueOnce({ report: fresh }).mockResolvedValueOnce(null)
    .mockResolvedValueOnce({ report: current })
  const root = await mountVersions(versionCheck)
  const readError = 'Source connection failed'
  await vi.waitFor(() => expect(notice(readError)).toBeDefined())
  // 所有来源都失败时仍保留本地版本，但不能给出可信的最新版本。
  expect(readText(root, '.stat-value')).toEqual(['v1.0.0', '—'])
  // 上次操作是读取，而不是在线检测；重试不能擅自切换操作。
  button(notice(readError)!, '重试').click()
  await vi.waitFor(() => expect(button(root, '前往发布页更新').disabled).toBe(false))
  button(root, '检测版本').click()
  const noReply = '无法连接桌面更新服务。'
  await vi.waitFor(() => expect(notice(noReply)).toBeDefined())
  expect(readText(root, '.stat-value')).toEqual(['v1.0.0', 'v2.0.0'])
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
  const versionCheck = vi.fn<VersionBridge>().mockResolvedValueOnce({ report: { ...fresh, sources: [] } })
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
  expect(readText(root, '.stat-value')).toEqual(['v1.0.0', '—'])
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
  expect(readText(root, '.stat-value')).toEqual(['v1.0.0', 'v2.0.0'])
  expect(readText(root, 'button')).not.toContain('前往发布页更新')
  // 恢复连接之后，以新报告确认发布页入口重新可用。
  button(notice(failed)!, '重试').click()
  await vi.waitFor(() => expect(button(root, '前往发布页更新').disabled).toBe(false))
  expect(versionCheck.mock.calls).toEqual([['read'], ['check'], ['check']])
})

test('工作树版本检测显示本地比较结果，不提供发布页入口', async () => {
  const checkout: ProgramVersions = { local: '1.0.0', configuration: '/checkout/resource/SSMT4-Linux/sources.toml',
    worktree: true, sources: [{ name: 'SSMT4-Linux' }] }
  const versionCheck = vi.fn<VersionBridge>().mockResolvedValueOnce({ report: checkout })
    .mockResolvedValueOnce({ report: { ...checkout,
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

test('网页版本检测提示只能在桌面端使用', async () => {
  const { root } = await mountSurface(VersionCheckSettings)
  // 网页没有可执行版本查询的进程，因此只提供桌面使用提示。
  expect(root.querySelector('button')).toBeNull()
  expect(notice('请在桌面应用中使用运维功能。')).toBeDefined()
})
