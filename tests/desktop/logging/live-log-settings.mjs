import assert from 'node:assert/strict'
import { mkdir, rmdir } from 'node:fs/promises'
import { join } from 'node:path'
import { until } from '../common/desktop-probe-cdp.mjs'

const settingsLink = '.titlebar__actions a[href$="/settings"]'

async function exerciseTokenValidation(page, home) {
  const input = '#github-token'
  const save = `form:has(${input}) button[type="submit"]`
  await page.click('#settings-menu-general a[href*="section=general"]')
  // 使用固定坏值，不读用户令牌；必须实际提交，才能发现原生校验抢先拦截。
  await page.replaceInput(input, 'invalid token')
  await page.click(save)
  // 草稿仍留在密码字段，拒绝不能表现成提交后清空。
  await until(() => page.run(`document.querySelector('${input}[aria-invalid="true"]')?.value === 'invalid token' &&
    document.getElementById('github-token-error')?.closest('.el-notification.app-feedback')?.checkVisibility() &&
    document.getElementById('github-token-error')?.textContent.includes('仅可使用')`),
    '令牌格式错误通过公共入口提示并保留草稿')
  await exerciseTokenSaveFailure(page, { home, input, save })
}

async function exerciseTokenSaveFailure(page, { home, input, save }) {
  const token = 'fixture_token'
  await page.replaceInput(input, token)
  // 只阻断临时 HOME 内的原子替换：输入合法，失败必须来自真实的桌面写请求。
  const blocked = join(home, '.SSMT4-Linux', 'config', 'github.token')
  try {
    await mkdir(blocked)
    await page.click(save)
    await until(() => page.run(`Array.from(document.querySelectorAll('.el-notification.app-feedback'))
      .some(el => el.checkVisibility() && el.textContent.includes('无法读写 GitHub 令牌。'))`), '令牌保存失败显示公共通知')
    assert.equal(await page.run(`document.querySelector('${input}').value`), token)
    assert.equal(await page.run(`Boolean(document.querySelector('form:has(${input}) [role="alert"]'))`), false)
    await rmdir(blocked)
  } catch (cause) {
    // 失败时由外层销毁隔离目录，同时保留检查或文件系统报错。
    throw new Error('隔离的令牌保存失败验收未通过', { cause })
  }
}

async function openLogSettings(page, home) {
  await page.click(settingsLink)
  await page.click('#settings-menu-maintenance a[href*="log-config"]')
  const directory = JSON.stringify(join(home, '.SSMT4-Linux', 'logs'))
  await until(() => page.run(`document.querySelector('#open-log-viewer') &&
    document.querySelector('.log-directory__path bdi')?.textContent === ${directory}`), '日志入口与固定目录')
}

export async function enterSettings(page, home) {
  const {run, click} = page
  // 等到首页挂载，再通过导航进入真正的日志设置页。
  // 从主窗口导航进入设置，确保菜单改动或路由错误也能被验收发现。
  await until(() => run(`Boolean(window.ssmt4Diagnostics && document.querySelector('${settingsLink}'))`),'设置入口')
  if (await run('window.ssmt4Desktop.resourceMissing')) {
    const modal = 'dialog[open][aria-labelledby=resource-loss-title]'
    await click(`${modal} form[method=dialog] button`)
    await until(() => run(`!document.querySelector('${modal}')`),'资源提示实际关闭')
  }
  await page.click(settingsLink)
  await exerciseTokenValidation(page, home)
  await page.click('#settings-menu-maintenance a[href*="cache-management"]')
  // 只更改临时 HOME 的下次启动策略，不启动清理；保存后的警告来自真实回执。
  await page.click('#cache-policy-onStartup')
  await page.click('form:has(#cache-policy-onStartup) button[type="submit"]')
  await until(() => run(`Array.from(document.querySelectorAll('.el-notification.app-feedback'))
    .some(el => el.checkVisibility() && el.textContent.includes('已保存的自动清理策略将在下次启动时生效。'))`), '页面显示缓存策略重启警告')
  await openLogSettings(page, home)
  assert.deepEqual(await run('Object.keys(window.ssmt4Diagnostics)'), ['openViewer', 'storagePolicy', 'setStoragePolicy'])
}

async function inspectStorageSettings(page, expected) {
  await until(() => page.run(`Boolean(document.querySelector('#log-storage-save:enabled'))`), '载入日志存储设置')
  // 读取控件当前值，既不读写 Vue 草稿，也不直接调用设置桥。
  const actual = await page.run(`Object.fromEntries([...document.querySelectorAll('input[id^="log-storage-"]')].map(input =>
    [input.id.slice('log-storage-'.length), input.type === 'checkbox' ? input.checked : input.valueAsNumber]))`)
  assert.deepEqual(actual, expected)
}

export async function exerciseStorageSettings(page, home) {
  const {run, click, replaceInput} = page
  const save = '#log-storage-save'
  const size = '#log-storage-maxFileMiB'
  const values = {maxFileMiB:4,maxFileAgeSeconds:900,maxSessionMiB:50,maxTotalMiB:256,maxFiles:15,maxDays:14}
  await inspectStorageSettings(page, {
    enabled:true, compress:true, rawGameCapture:false, maxFileMiB:20, maxFileAgeSeconds:0,
    maxSessionMiB:0, maxTotalMiB:512, maxFiles:10, maxDays:0,
  })
  await click('#log-storage-enabled')
  await click('#log-storage-compress')
  await replaceInput(size, 0)
  await until(() => run(`!document.querySelector('${save}').disabled`), '关闭压缩后允许不限制单文件大小')
  await click('#log-storage-compress')
  // 先验证压缩依赖与数值上限，再通过同一表单保存全部字段。
  await until(() => run(`document.querySelector('${save}').disabled &&
    document.getElementById('log-storage-error')?.closest('.el-notification.app-feedback')?.checkVisibility() &&
    document.getElementById('log-storage-error')?.textContent.includes('大于 0')`), '浮动校验提示说明压缩需启用大小轮转')
  await replaceInput(size, 65)
  await until(() => run(`document.querySelector('${save}').disabled && document.querySelector('${size}').getAttribute('aria-invalid') === 'true'`), '超出大小上限无法保存')
  for (const [key,value] of Object.entries(values)) await replaceInput(`#log-storage-${key}`, value)
  assert.equal(await run(`document.querySelector('label[for="log-storage-maxFileAgeSeconds"] + .badge').textContent.trim()`), '15 分钟')
  await click('#log-storage-rawGameCapture')
  await click(save)
  await until(() => run(`document.querySelector('.el-message.app-feedback')?.textContent.includes('日志设置已保存。')`), '保存日志设置')

  // 离开页面销毁表单，再进入时必须从写者读取，而不是沿用组件草稿。
  await click('.titlebar__nav a:first-child')
  await until(() => run(`!document.querySelector('${save}')`), '离开日志设置页面')
  await openLogSettings(page, home)
  await inspectStorageSettings(page, {enabled:false,compress:true,rawGameCapture:true,...values})
}
