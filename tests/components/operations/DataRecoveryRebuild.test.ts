import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import type { MetadataItem } from '@/desktop/bridge'
import { button, notice } from './dom'
import { checkbox, confirmDialog, host, initial, mount, preview } from './rebuildFixtures'
import { control } from './recoveryFixtures'

test('受阻的重建仍预览可恢复值和缺失项，但不能确认', async () => {
  // 整次重建的阻断不等于某个候选不健康，预览仍须告诉用户本来可恢复什么。
  const blocker = '存在未结束的下载任务'
  const metadata = host({ ...initial, rebuild: { ...preview, blocker } })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(control(root, 'rebuild')?.disabled).toBe(true))
  const card = root.querySelector('#metadata-rebuild-preview')!
  const row = (status: string) => card.querySelector(`[data-rebuild-status="${status}"]`)?.textContent
  expect(card.querySelector('[role="alert"]')?.textContent).toContain(blocker)
  expect(row('trusted')).toContain('可信恢复副本')
  expect(row('trusted')).toContain('需重新配置： arguments')
  expect(row('original')).toContain('已校验的旧库数据')
  expect(row('unavailable')).toContain('其他数据库数据')
  expect(row('unavailable')).toContain('其余记录无法核验')
  expect(checkbox(card, 'launch').disabled).toBe(true)
  control(root, 'rebuild').click()
  expect(root.querySelector('dialog[open]')).toBeNull()
  expect(metadata.rebuild).not.toHaveBeenCalled()
})

test('不可核验的外部目录在恢复清单和重建预览中显示各自原因，不允许还原', async () => {
  const reasons = [
    ['importAccessDenied', '权限被拒绝'],
    ['importChanged', '与原游戏目录不符'],
    ['importMissingEntry', '缺少主程序'],
    ['importOffline', '原游戏目录已离线'],
    ['importUnknown', '无法核实已导入的游戏目录'],
  ] as const
  // 相同宿主原因会进入检查报告与重建预览，两处都必须按实际原因翻译。
  const items: MetadataItem[] = reasons.map(([key]) => ({
    id: key, key, kind: 'game_directory_imports', fields: [], generation: 1, actions: [],
    state: 'unavailable', reason: `dataRecovery.reason.${key}`,
  }))
  const metadata = host({ ...initial, items, rebuild: {
    ...preview, blocker: 'dataRecovery.reason.importAccessDenied',
    items: reasons.map(([key]) => ({ kind: 'game_directory_imports', key, status: 'unavailable',
      reason: `dataRecovery.reason.${key}`, needsConfiguration: [] })),
  } })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(control(root, 'toggle-groups')).not.toBeNull())
  control(root, 'toggle-groups').click()
  await nextTick()

  const card = root.querySelector('#metadata-rebuild-preview')!
  expect(card.querySelector('[role="alert"]')?.textContent).toContain('权限被拒绝')
  // 在两张表里按对象键核对文案和可选性，不能仅匹配页面任意一处。
  for (const [key, text] of reasons) {
    const rebuild = card.querySelector(`[data-key="${key}"]`)!
    const report = root.querySelector(`[data-key="${key}"][data-source="trusted"]`)!
    expect(rebuild.textContent).toContain(text)
    expect(report.textContent).toContain(text)
    expect(rebuild.querySelector('input:enabled')).toBeNull()
    expect(report.querySelector('input')).toBeNull()
  }
  expect(root.textContent).not.toContain('dataRecovery.reason.import')
  expect(control(root, 'rebuild').disabled).toBe(true)
})

test('数据库重建只保存明确选中的完整项目，关联必须同时选择同一任务的安装', async () => {
  const metadata = host()
  const { root } = await mount(metadata)
  const card = await vi.waitFor(() => {
    expect(control(root, 'rebuild')?.disabled).toBe(true)
    return root.querySelector('#metadata-rebuild-preview')!
  })
  // 候选可通过核验也不代表已获得恢复授权，初始必须是空选择。
  expect(card.querySelector('input:checked')).toBeNull()
  // 即使主库不可用，来自同一游戏的候选也应在同一个预览分组中。
  expect(card.querySelector('[scope="rowgroup"]')?.textContent).toContain('demo')
  // 结构不是一项用户可授予的权限；离线安装也不能借由同组其他条目恢复。
  expect(card.querySelector('[data-kind="database"][data-key="schema"] input:disabled')).not.toBeNull()
  expect(card.querySelector('[data-key="other/job"]')?.textContent).toContain('安装卷不在线')
  expect(card.querySelector('[data-key="other/job"] input:disabled')).not.toBeNull()
  expect(card.textContent).toContain('配置指定的运行组件版本（未核验）： Proton: GE-Proton10-3')
  expect(card.textContent).toContain('须同时勾选同一任务的已核验安装： demo/job')
  // 先勾选目录绑定，审阅不得自行补选同一安装任务。
  checkbox(card, 'directory').click()
  await nextTick()
  expect(control(root, 'rebuild').disabled).toBe(true)
  expect(checkbox(card, 'install').checked).toBe(false)
  checkbox(card, 'install').click()
  await nextTick()
  const dialog = await confirmDialog(root, 'rebuild')
  expect(dialog.textContent).toContain('同一存储卷')
  expect(dialog.textContent).toContain('保留现存的原数据库及其随附日志')
  expect(dialog.textContent).toContain('不重放归档历史，也不启动任务')
  expect(dialog.textContent).toContain('外部游戏目录登记 — demo')
  expect(dialog.textContent).toContain('游戏安装登记 — demo/job')
  expect(dialog.textContent).not.toContain('游戏启动配置')
  expect(dialog.textContent).not.toContain('other/job')
  // 返回只关闭审阅，不发送请求；允许随后用同一份预览另行确认。
  button(dialog, '返回').click()
  expect(metadata.rebuild).not.toHaveBeenCalled()

  control(await confirmDialog(root, 'rebuild'), 'confirm').click()
  // 提交所选关联和安装，不把结构、离线记录或未选环境混进授权。
  await vi.waitFor(() => expect(control(root, 'restart')).not.toBeNull())
  const progress = root.querySelector('#metadata-plan-progress[data-scope="database"][data-phase="queued"]')
  expect(progress?.textContent).toContain('数据库重建')
  expect(progress?.querySelector('[data-verified]')).toBeNull()
  expect(metadata.rebuild).toHaveBeenCalledExactlyOnceWith({ reportId: initial.reportId, items: ['directory', 'install'] })
  expect(metadata.plan).not.toHaveBeenCalled()
  expect(metadata.restart).not.toHaveBeenCalled()
  expect(control(root, 'rebuild').disabled).toBe(true)
  expect(root.querySelector('#metadata-rebuild-receipt')).toBeNull()

  // 已排队但尚未发布可以取消；原勾选不能默默带入下一次提交。
  control(root, 'cancel').click()
  await vi.waitFor(() => expect(checkbox(card, 'launch').disabled).toBe(false))
  expect(control(root, 'rebuild').disabled).toBe(true)
  expect(card.querySelector('input:checked')).toBeNull()
  expect(metadata.cancel).toHaveBeenCalledOnce()
  checkbox(card, 'launch').click()
  await nextTick()
  control(await confirmDialog(root, 'rebuild'), 'confirm').click()
  await vi.waitFor(() => expect(control(root, 'restart')).not.toBeNull())
  control(await confirmDialog(root, 'restart'), 'confirm').click()
  expect(metadata.restart).toHaveBeenCalledOnce()
  // 重启回复仍表示旧窗口收到请求，不代表下一会话已成功发布。
  await vi.waitFor(() => expect(control(root, 'restart').disabled).toBe(false))
  expect(root.querySelector('#metadata-rebuild-receipt')).toBeNull()
})

test('没有可选项时仅能显式确认宿主允许的纯结构重建', async () => {
  // 两份报告都没有业务候选；空选择的授权只来自结构状态。
  const items = preview.items.filter(item => !('id' in item))
  const withoutSchema = { ...initial, rebuild: { ...preview, items } }
  const metadata = host(withoutSchema)
  const schemaOnly = { ...withoutSchema, rebuild: { ...withoutSchema.rebuild, schemaOnly: true } }
  metadata.check.mockResolvedValueOnce({ value: schemaOnly })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(control(root, 'rebuild')?.disabled).toBe(true))
  control(root, 'check').click()
  await vi.waitFor(() => expect(control(root, 'rebuild').disabled).toBe(false))
  const dialog = await confirmDialog(root, 'rebuild')
  expect(dialog.textContent).toContain('此次仅重建数据库结构，不恢复业务项目。')
  control(dialog, 'confirm').click()
  expect(metadata.rebuild).toHaveBeenCalledExactlyOnceWith({ reportId: initial.reportId, items: [] })
})

test('重启后的普通窗口直接读取宿主发布回执，不需要再次校验', async () => {
  const rebuiltAt = 1712345000456
  // 新会话没有旧窗口的待办和本地状态，只依赖原生落盘的回执。
  // 两种发布动作来自不同回执，不能把数据库时间借作档案时间。
  const browserProfileRebuiltAt = rebuiltAt + 2000
  const metadata = host({ ...initial, mode: 'normal', rebuild: undefined, rebuiltAt, browserProfileRebuiltAt })
  const { root } = await mount(metadata, false)
  // 启停时间按 Unix 秒展示，发布回执按毫秒，不能使用同一转换。
  await vi.waitFor(() => expect(root.querySelector('#metadata-rebuild-receipt')?.textContent)
    .toContain(new Date(rebuiltAt).toLocaleString('zh-CN')))
  expect(root.querySelector('#metadata-profile-receipt')?.textContent)
    .toContain(new Date(browserProfileRebuiltAt).toLocaleString('zh-CN'))
  // 旧回执只有各自的完成时间，不允许猜测逐项结果。
  for (const id of ['metadata-rebuild-receipt', 'metadata-profile-receipt']) {
    const receipt = root.querySelector(`#${id}`)
    expect(receipt?.textContent).toContain('旧回执仅记录完成时间，没有逐项明细。')
    expect(receipt?.querySelector('[data-outcome]')).toBeNull()
  }
  expect(root.querySelector('#metadata-plan-progress')).toBeNull()
  expect(root.querySelector('#metadata-profile-rebuild')).toBeNull()
  expect(metadata.check).not.toHaveBeenCalled()

  // 新待办可以和上一轮历史回执并存，摘要不得被当作本轮完成。
  metadata.check.mockResolvedValueOnce({ value: {
    ...initial, rebuiltAt, browserProfileRebuiltAt, pending: true,
    planProgress: { scope: 'database', phase: 'publishing', items: [] },
  } })
  control(root, 'check').click()
  await vi.waitFor(() => expect(root.querySelector('#metadata-plan-progress[data-phase="publishing"]')?.textContent)
    .toContain('已开始应用'))
  expect(root.querySelector('#metadata-rebuild-receipt')?.textContent).toContain('上一次完成的数据库重建')
  expect(root.querySelector('#metadata-plan-progress')?.textContent).not.toContain('恢复已完成')
})

test('重建报告过期后只能提交重新校验所得的预览', async () => {
  const metadata = host()
  const fresh = {
    ...initial, reportId: 'c'.repeat(64),
    rebuild: { ...preview, items: [{ ...preview.items[0]!, id: 'fresh-launch' }] },
  }
  // 变更来自宿主才可判为过期；保留诊断号，不展示底层文本。
  metadata.rebuild.mockResolvedValueOnce({ error: 'private diagnostic', errorCode: 'METADATA_REPORT_STALE', operationId: 'rebuild-stale' })
  metadata.check.mockResolvedValueOnce({ value: fresh })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(checkbox(root, 'launch')?.disabled).toBe(false))
  checkbox(root, 'launch').click()
  await nextTick()
  control(await confirmDialog(root, 'rebuild'), 'confirm').click()
  await vi.waitFor(() => expect(notice('报告已过期，请重新校验并查看新报告后继续。 [诊断 rebuild-stale]')).toBeDefined())
  expect(control(root, 'rebuild').disabled).toBe(true)
  expect(control(root, 'restart')).toBeNull()
  expect(root.textContent).not.toContain('private diagnostic')

  // 新报告与新候选均使用不同标识，旧的选择不能自动带入。
  control(root, 'check').click()
  await vi.waitFor(() => expect(checkbox(root, 'fresh-launch')?.disabled).toBe(false))
  expect(control(root, 'rebuild').disabled).toBe(true)
  expect(checkbox(root, 'fresh-launch').checked).toBe(false)
  checkbox(root, 'fresh-launch').click()
  await nextTick()
  control(await confirmDialog(root, 'rebuild'), 'confirm').click()
  expect(metadata.rebuild.mock.calls).toEqual([
    [{ reportId: initial.reportId, items: ['launch'] }],
    [{ reportId: fresh.reportId, items: ['fresh-launch'] }],
  ])
})
