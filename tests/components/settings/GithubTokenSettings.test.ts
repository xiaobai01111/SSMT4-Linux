import { expect, test, vi } from 'vitest'
import { nextTick } from 'vue'
import GithubTokenSettings from '@/components/settings/general/GithubTokenSettings.vue'
import type { IpcFailure } from '@/desktop/bridge'
import { mountSurface } from '../support/mount'
import { button, enter, failure, notice, t } from './fixtures'

// 保留读取、存储与清除的参数差异；宿主策略不会把令牌作为回执返回。
async function mountToken(githubToken: (token?: string | null) => Promise<boolean | IpcFailure | null>) {
  const { root } = await mountSurface(GithubTokenSettings, { globals: { ssmt4Preferences: { githubToken } } })
  const form = root.querySelector('form')!
  return { root, form, input: form.querySelector('input')!, save: button(form, 'settings.github.save') }
}

// 手动提交覆盖回车入口，例如按钮禁用时也要阻断非法草稿。
function submit(form: HTMLFormElement) {
  form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
}

test('已有令牌只显示状态，保存完成后清空草稿，清除使用显式空值', async () => {
  // 先从宿主读到“已配置”，将状态恢复与随后写入新令牌分开验证。
  const saved = Promise.withResolvers<boolean>()
  const bridge = vi.fn().mockResolvedValueOnce(true).mockReturnValueOnce(saved.promise).mockResolvedValueOnce(false)
  const { root, form, input, save } = await mountToken(bridge)
  await vi.waitFor(() => expect(root.textContent).toContain(t('settings.github.tokenConfigured')))
  expect(bridge.mock.calls).toEqual([[]])
  expect(input.type).toBe('password')
  expect(input.autocomplete).toBe('off')
  expect(input.value).toBe('')

  // 网络等待和重复提交不会向另一出口传输明文，也不会再打开保存请求。
  const token = 'fixture-token_private-48'
  const stored = vi.spyOn(Storage.prototype, 'setItem')
  await enter(input, token)
  expect(save.disabled).toBe(false)
  submit(form)
  submit(form)
  await nextTick()
  expect(input.disabled).toBe(true)
  expect(button(form, 'settings.github.clearToken').disabled).toBe(true)
  // 对话框里可有输入值，但通知正文和可序列化属性不能带出明文。
  expect(bridge.mock.calls).toEqual([[], [token]])
  expect(document.body.textContent).not.toContain(token)
  expect(input.getAttribute('value')).toBeNull()
  expect(stored).not.toHaveBeenCalled()

  // 最后一条 IPC 必须是清除命令，不能复用读状态或空字符串保存。
  saved.resolve(true)
  await vi.waitFor(() => expect(input.value).toBe(''))
  expect(save.disabled).toBe(true)
  button(form, 'settings.github.clearToken').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('settings.github.anonymousQuota')))
  expect(bridge.mock.calls).toEqual([[], [token], [null]])
  expect(root.textContent).not.toContain(t('settings.github.clearToken'))
  expect(document.body.innerHTML).not.toContain(token)
})

test('只读挂载拒绝保存 GitHub 令牌时保留密码草稿与已配置状态', async () => {
  const problem = failure('native token refusal')
  const bridge = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce({ ...problem, errorCode: 'CONFIG_READ_ONLY' })
  const { root, form, input, save } = await mountToken(bridge)
  await vi.waitFor(() => expect(root.textContent).toContain(t('settings.github.tokenConfigured')))
  const token = 'fixture-token_private-48'
  await enter(input, token)
  submit(form)
  await notice(`${t('configSave.readOnly')} [诊断 ${problem.operationId}]`)
  expect(input.value).toBe(token)
  expect(save.disabled).toBe(false)
  expect(root.textContent).toContain(t('settings.github.tokenConfigured'))
  expect(document.body.textContent).not.toContain(token)
  expect(bridge.mock.calls).toEqual([[], [token]])
})

test('非法格式和超长令牌不交给宿主；合法重试仍使用安全提示', async () => {
  const bridge = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(failure('宿主保存失败'))
    .mockResolvedValueOnce(true)
  // 匿名状态也允许填写新令牌；原生格式校验不能替代页面反馈。
  const { root, form, input } = await mountToken(bridge)
  await vi.waitFor(() => expect(input.disabled).toBe(false))
  await enter(input, 'not.valid')
  submit(form)
  await notice(t('settings.github.invalidToken'))
  expect(input.getAttribute('aria-invalid')).toBe('true')
  expect(input.getAttribute('aria-describedby')).toContain('github-token-error')
  expect(document.activeElement).toBe(input)
  expect(bridge).toHaveBeenCalledTimes(1)

  // 编程赋值可绕过键盘的 maxlength 限制；表单自身仍应拒绝超长草稿。
  await enter(input, 'a'.repeat(257))
  submit(form)
  await nextTick()
  expect(input.getAttribute('aria-invalid')).toBe('true')
  expect(bridge).toHaveBeenCalledTimes(1)
  // 保存被拒绝时仅保留当前密码框的草稿，便于在同一表单重试。
  const token = 'new_fixture-token'
  await enter(input, token)
  submit(form)
  const error = await notice(t('settings.github.accessFailed'))
  expect(error.textContent).not.toContain('宿主保存失败')
  expect(error.textContent).not.toContain(token)
  expect(input.value).toBe(token)
  expect(input.getAttribute('aria-invalid')).toBe('false')
  submit(form)
  await vi.waitFor(() => expect(root.textContent).toContain(t('settings.github.tokenConfigured')))
  expect(input.value).toBe('')
})

test('读取失败没有伪造匿名状态，重试成功才揭示当前配额', async () => {
  const bridge = vi.fn().mockResolvedValueOnce(null).mockResolvedValueOnce(false)
  const { root } = await mountToken(bridge)
  const alert = await notice(t('settings.github.accessFailed'))
  // 空回执表示拒绝访问，不能被误判为合法的 false。
  expect(root.querySelector('[role="status"]')).toBeNull()
  // 真正的重试按钮走无参数读取，不得误清除已存在的宿主凭据。
  button(alert, 'settings.retry').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('settings.github.anonymousQuota')))
  expect(bridge.mock.calls).toEqual([[], []])
})

test('换盘拒绝清除令牌时保留已配置状态，不重放请求或显示发布成功', async () => {
  const bridge = vi.fn().mockResolvedValueOnce(true)
    .mockResolvedValueOnce({ ...failure('fixture-private-path'), errorCode: 'STORAGE_VOLUME_CHANGED' })
  const { root } = await mountToken(bridge)
  await vi.waitFor(() => expect(root.textContent).toContain(t('settings.github.tokenConfigured')))
  button(root, 'settings.github.clearToken').click()
  // 换盘提示走公开的原因键，不能把宿主原文或保存成功信息带进界面。
  const warning = await notice(t('dataRecovery.reason.volumeChanged'))
  expect(warning.textContent).not.toContain('fixture-private-path')
  expect(root.textContent).toContain(t('settings.github.tokenConfigured'))
  expect(bridge.mock.calls).toEqual([[], [null]])
})

test('发布后读不到 GitHub 状态时，不展示旧配额且只允许重新读取', async () => {
  const bridge = vi.fn().mockResolvedValueOnce(false)
    .mockResolvedValueOnce({ ...failure('目录同步失败'), errorCode: 'CONFIG_PUBLISHED_UNSYNCED' })
    .mockResolvedValueOnce(failure('只读查询失败')).mockResolvedValueOnce(true)
  const { root, form, input, save } = await mountToken(bridge)
  await vi.waitFor(() => expect(root.textContent).toContain(t('settings.github.anonymousQuota')))
  await enter(input, 'fixture-key')
  submit(form)
  await notice(t('configSave.unsynced'))
  // 不能用上一次匿名读数代替发布后的未知状态，也不能鼓励再次发送同一令牌。
  const pending = await notice(t('configSave.unconfirmed'))
  expect(root.textContent).not.toContain(t('settings.github.anonymousQuota'))
  expect(root.textContent).not.toContain(t('settings.github.tokenConfigured'))
  expect(input.value).toBe('')
  expect(save.disabled).toBe(true)
  button(pending, 'configSave.readCurrent').click()
  await vi.waitFor(() => expect(root.textContent).toContain(t('settings.github.tokenConfigured')))
  expect(bridge.mock.calls).toEqual([[], ['fixture-key'], [], []])
})
