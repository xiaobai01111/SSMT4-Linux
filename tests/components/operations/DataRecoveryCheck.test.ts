import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import App from '@/App.vue'
import type { MetadataStatus, ProtonReply } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { notice } from './dom'
import { control, option, row } from './recoveryFixtures'
import { confirmation, gameConfig, host, mount, report } from './recoveryReportFixtures'

test('过期报告不留下待办或选择；重新校验后只提交新报告的标识', async () => {
  const metadata = host()
  const fresh = { ...report, reportId: 'fresh-check', items: [{ ...gameConfig, id: 'fresh-game' }] }
  // 宿主拒绝过期报告后，既不能沿用旧项目 ID，也不能暴露底层异常原文。
  metadata.plan.mockResolvedValueOnce({ error: 'stale before apply', errorCode: 'METADATA_REPORT_STALE', operationId: 'a-1-b' })
  metadata.check.mockResolvedValueOnce({ value: fresh })
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(row(root, 'config-game')).toBeTruthy())
  option(row(root, 'config-game'), 'restore').click()
  await nextTick()
  control(await confirmation(root, 'plan'), 'confirm').click()
  await vi.waitFor(() => expect(notice('报告已过期，请重新校验并查看新报告后继续。 [诊断 a-1-b]')).toBeDefined())
  expect(root.querySelector('#metadata-plan-progress')).toBeNull()
  expect(control(root, 'cancel')).toBeNull()
  expect(control(root, 'restart')).toBeNull()
  // 失败后旧报告仍可读，但相同的项目不能继续授权保存。
  expect(control(root, 'plan').disabled).toBe(true)
  expect(row(root, 'config-game').querySelector('fieldset')?.disabled).toBe(true)
  expect(option(row(root, 'config-game'), 'skip').checked).toBe(true)
  expect(root.textContent).not.toContain('stale before apply')

  // 复查返回了新报告，不能把旧的方向选择迁移过去。
  control(root, 'check').click()
  await vi.waitFor(() => expect(root.querySelector('input[name="fresh-game"]')).not.toBeNull())
  expect(option(row(root, 'config-game'), 'skip').checked).toBe(true)
  // 先看见新项目并重新选择，才允许用第二份报告提交。
  option(row(root, 'config-game'), 'accept').click()
  await nextTick()
  control(await confirmation(root, 'plan'), 'confirm').click()
  expect(metadata.plan).toHaveBeenLastCalledWith({ reportId: 'fresh-check', items: [{ id: 'fresh-game', action: 'accept' }] })
})

test('手工检查停止由最终回执确认；重新打开只保留旧报告，不授权恢复', async () => {
  const metadata = host()
  const check = Promise.withResolvers<ProtonReply<MetadataStatus>>()
  metadata.check.mockReturnValueOnce(check.promise)
  // 从真实应用窗口切页，检查归窗口而不是单个设置组件持有。
  const path = '/settings?section=data-recovery'
  const { root, router } = await mountSurface(App, { path, globals: { ssmt4Desktop: { metadata } } })
  await vi.waitFor(() => expect(option(row(root, 'config-game'), 'restore').disabled).toBe(false))
  option(row(root, 'config-game'), 'restore').click()
  control(root, 'check').click()
  await nextTick()
  expect(control(root, 'check').disabled).toBe(true)
  control(root, 'cancel-check').click()
  await vi.waitFor(() => expect(root.textContent).toContain('已请求停止'))
  // 宿主只有手工校验令牌可以定位这次在途操作，停止请求须沿用它。
  const [id] = metadata.check.mock.calls[0]!
  expect(id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/)
  expect(metadata.cancelCheck).toHaveBeenCalledExactlyOnceWith(id)
  expect(control(root, 'cancel-check').disabled).toBe(true)
  expect(root.querySelector('#metadata-check-cancelled')).toBeNull()

  // 换页期间的停止回执仍属于同一笔检查，旧报告不允许恢复或重新启动后台检查。
  await router.push('/about')
  check.resolve({ error: '已停止', errorCode: 'METADATA_CHECK_CANCELLED' })
  await router.push(path)
  await vi.waitFor(() => expect(root.querySelector('#metadata-check-cancelled')?.textContent).toContain('保留上一次完成的校验结果'))
  expect(row(root, 'config-game').querySelector('fieldset')?.disabled).toBe(true)
  expect(option(row(root, 'config-game'), 'skip').checked).toBe(true)
  expect(control(root, 'plan').disabled).toBe(true)
  expect(metadata.status).toHaveBeenCalledOnce()
  expect(metadata.check).toHaveBeenCalledOnce()
  expect(document.querySelector('.el-notification.app-feedback')).toBeNull()

  // 随后独立失败的校验不应沿用上一笔已停止的结算结果。
  metadata.check.mockResolvedValueOnce({ error: '校验未完成' })
  control(root, 'check').click()
  await vi.waitFor(() => expect(notice('未能完成一致性校验。')).toBeDefined())
  await router.push('/about')
  await router.push(path)
  await vi.waitFor(() => expect(root.textContent).toContain('请重新校验后再操作待办。'))
  expect(row(root, 'config-game').querySelector('fieldset')?.disabled).toBe(true)
  expect(metadata.status).toHaveBeenCalledOnce()

  // 只有下一次成功答复能解锁现有报告中的恢复操作，不是切页或再次点击。
  metadata.check.mockResolvedValueOnce({ value: { ...report, items: [{ ...gameConfig, id: 'new-result' }] } })
  control(root, 'check').click()
  await vi.waitFor(() => expect(root.querySelector('input[name="new-result"]')).not.toBeNull())
  expect(root.querySelector('#metadata-check-cancelled')).toBeNull()
  expect(row(root, 'config-game').querySelector('fieldset')?.disabled).toBe(false)
})

test.each([
  { label: '结果已进入发布', reply: { value: { requested: false } }, warning: undefined },
  { label: '停止请求失败', reply: { error: '通信失败', operationId: 'a-1-b' }, warning: '未能请求停止检查。 [诊断 a-1-b]' },
])('$label时仍以检查最终回执为准', async ({ reply, warning }) => {
  // 控制停止回执与检查回执先后到达，防止把“请求中”误报为已停止。
  const metadata = host()
  const check = Promise.withResolvers<ProtonReply<MetadataStatus>>()
  metadata.check.mockReturnValueOnce(check.promise)
  metadata.cancelCheck.mockResolvedValueOnce(reply)
  const { root } = await mount(metadata)
  await vi.waitFor(() => expect(control(root, 'check').disabled).toBe(false))
  control(root, 'check').click()
  await nextTick()
  control(root, 'cancel-check').click()
  await vi.waitFor(() => {
    if (warning) expect(notice(warning)).toBeDefined()
    expect(control(root, 'cancel-check').disabled).toBe(!warning)
  })
  expect(control(root, 'check').disabled).toBe(true)
  expect(root.querySelector('#metadata-check-cancelled')).toBeNull()
  // 正在发布或通信失败都不会替代真正的检查结果。
  check.resolve({ value: { ...report, items: [] } })
  await vi.waitFor(() => expect(root.textContent).toContain('本次报告没有条目。'))
  expect(root.querySelector('#metadata-check-cancelled')).toBeNull()
  expect(root.querySelector('#metadata-cancel-check')).toBeNull()
  await vi.waitFor(() => expect(document.querySelector('.el-notification.app-feedback')).toBeNull())
})
