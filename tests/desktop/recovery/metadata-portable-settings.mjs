import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdir, readFile, readdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { parse as parseToml } from 'smol-toml'
import { until } from '../common/desktop-probe-cdp.mjs'
import { assertPrivateFile, assertTextFile, configFields } from '../common/desktop-probe-files.mjs'
import { folderPicker } from './metadata-diagnostic-report.mjs'

const modal = '#portable-settings-dialog:modal'
const rescueModal = '#rescue-portable-dialog:modal'

// 文件选择或核验已明确失败时立即报告界面原因，而非耗尽轮询时限。
function visible(page, selector, description, chooserStatus = null) {
  return until(() => page.run(`(() => {
    const node = document.querySelector(${JSON.stringify(selector)})
    return node?.checkVisibility() && node.innerText.trim()
  })()`).then(async value => {
    if (!value && chooserStatus) {
      const notice = await page.run(`(() => {
        const notice = document.querySelector(${JSON.stringify(chooserStatus)})
        return notice?.checkVisibility() && notice.innerText.trim()
      })()`)
      if (notice) throw new Error(`${description}失败：${notice}`)
    }
    return value
  }), description)
}

function packageSource(text) {
  // 来源标识必须取自已认证的字段，而不是文件名或摘要。
  return parseToml(text).sourceId
}

export async function preparePortableRescueFixture({ env, home, root }) {
  const command = args => JSON.parse(execFileSync(env.SSMT4_HOST_BINARY, args, { env, cwd: root, encoding: 'utf8', timeout: 5000 }))
  const [game] = command(['resource-update', 'games'])
  assert.ok(game?.id)
  const expected = command(['ui-preferences', 'home-games', 'select', game.id])
  // 救援窗口只核验。由健康安装创建带校验值的备份和独立恢复码。
  const { packageText, recoveryCode } = command(['ui-metadata', 'portable-export'])
  const path = join(home, 'rescue-settings.toml')
  await writeFile(path, packageText, { mode: 0o600, flag: 'wx' }).catch(cause => {
    throw new Error('无法写入只读救援的私有设置包', { cause })
  })
  return { sourceId: packageSource(packageText), recoveryCode, expected, path }
}

export async function provePortableReadOnly(page, { env, backup }) {
  await page.click('#rescue-portable-open')
  await folderPicker(env, backup.path)
  assert.match(await visible(page, `${rescueModal} #rescue-portable-help`, '独立核验范围', '#rescue-portable-status'), /working installation|可正常工作的安装/)
  await page.replaceInput(`${rescueModal} #rescue-portable-code`, backup.recoveryCode)
  await page.click(`${rescueModal} #rescue-portable-verify`)
  // 只读救援应显示可用投影，但不能把恢复码或包路径回显给用户。
  const text = await visible(page, `${rescueModal} #rescue-portable-preview`, '无需原数据的核验结果')
  assert.ok(text.includes(backup.sourceId))
  assert.ok(text.includes(backup.expected.ids.join(', ')))
  assert.match(text.split('\n').at(-1), new RegExp(`${backup.expected.selected}$`))
  assert.ok(!text.includes(backup.recoveryCode) && !text.includes(backup.path))
  assert.equal(await page.run(`!document.querySelector('${rescueModal} #rescue-portable-form').checkVisibility()`), true)
  await page.click(`${rescueModal} #rescue-portable-close`)
}

async function openPackage(page, env, path) {
  // 首次报告会把导入按钮向下推，等数据和入场动画就绪再用真实鼠标定位。
  await until(() => page.run(`(() => {
    const group = document.querySelector('#portable-settings-import:enabled')?.closest('.utility-group')
    return !!group && !group.classList.contains('initial-loading-hint') && !group.getAnimations().length
  })()`), '首次报告加载后的设置导入入口')
  // 系统选择器选定文件不代表包已经验证，仍需独立的输入窗口。
  await page.click('#portable-settings-import')
  await folderPicker(env, path)
  await visible(page, `${modal} #portable-settings-dialog-title`, '分开输入恢复码的核验窗口', '#portable-settings-status')
}

async function verify(page, code) {
  await page.replaceInput(`${modal} #portable-settings-code`, code)
  await page.click(`${modal} #portable-settings-verify`)
}

// 页面重新进入后才核对业务回读回执，不能沿用排队窗口的文字。
async function restartPortable(first, { pageAt, maintenance }) {
  await first.click('#metadata-restart')
  await first.click('#metadata-confirm')
  const restarted = await pageAt(1)
  await maintenance(restarted)
  assert.match(await visible(restarted, '#portable-settings-readback', '重启后独立回读回执'), /已回读验证首页游戏列表与选中的游戏/)
  return restarted
}

// 两个还原场景都需要从同一资源库获取可区分的选择，回读使用原生状态。
function portableFixture(nativeCommand) {
  const [one, two] = nativeCommand(['resource-update', 'games']).slice(0, 2).map(game => game.id)
  assert.ok(one && two && one !== two)
  const games = (...args) => nativeCommand(['ui-preferences', 'home-games', ...args])
  const status = () => nativeCommand(['ui-metadata', 'status'])
  return { one, two, games, status }
}

export async function provePortableFallback(first, { env, home, pageAt, maintenance, quit, nativeCommand }) {
  const { one, two, games, status } = portableFixture(nativeCommand)
  const exportSettings = () => nativeCommand(['ui-metadata', 'portable-export'])
  await maintenance(first)
  // 两份包来自同一安装但有独立恢复码和实际版本差异。
  const expected = games('select', one)
  const older = exportSettings()
  const current = games('select', two)
  const newer = exportSettings()
  assert.notEqual(newer.recoveryCode, older.recoveryCode)
  assert.equal(packageSource(newer.packageText), packageSource(older.packageText), '两份独立备份来自同一安装')
  assert.equal(nativeCommand(['ui-metadata', 'portable-inspect'], newer).homeGameSelected, two)

  nativeCommand(['ui-preferences', 'theme', 'light'])
  const globalPath = join(home, '.SSMT4-Linux/config/global.conf')
  const active = await readFile(globalPath, 'utf8')
  const oldPath = join(home, 'older-settings.toml')
  const newPath = join(home, 'newer-settings.toml')
  // 保留文件结构和合法选项，只改被认证的正文；正确恢复码仍须失败。
  const damagedText = newer.packageText.replace(`home_game_selected = "${two}"`, `home_game_selected = "${one}"`)
  assert.equal(parseToml(damagedText).fields.home_game_selected, one)
  try {
    await writeFile(oldPath, older.packageText, { mode: 0o600, flag: 'wx' })
    await writeFile(newPath, damagedText, { mode: 0o600, flag: 'wx' })
  } catch (cause) {
    throw new Error('无法准备较早完好和较新受损的独立设置包', { cause })
  }
  await openPackage(first, env, newPath)
  await verify(first, newer.recoveryCode)
  // 损坏包即使用本身的正确恢复码，也不能生成待办或写活动配置。
  assert.match(await visible(first, `${modal} [role=alert]`, '正确恢复码也不能核验受损的较新备份'), /无法验证此文件/)
  assert.equal(await first.run(`Boolean(document.querySelector('${modal} #portable-settings-apply:enabled'))`), false)
  assert.equal(status().pending, false)
  await assertTextFile(globalPath, active)
  await first.click(`${modal} #portable-settings-cancel`)

  // 回退必须重新选文件；不能把较新包的恢复码用于较早版本。
  await openPackage(first, env, oldPath)
  await verify(first, newer.recoveryCode)
  assert.match(await visible(first, `${modal} [role=alert]`, '较新备份的恢复码不能授权较早备份'), /无法验证此文件/)
  await verify(first, older.recoveryCode)
  const incoming = await visible(first, `${modal} #portable-settings-incoming`, '重新核验的较早备份')
  assert.ok(incoming.includes(expected.ids.join(', ')) && incoming.endsWith(one))
  await first.click(`${modal} #portable-settings-apply`)
  assert.match(await visible(first, '#portable-settings-status', '已排队但未应用的提示'), /还原尚未应用/)
  // 只有监督重启应用排队结果；当前会话仍读到较新的设置。
  assert.equal(status().planProgress?.phase, 'queued')
  assert.deepEqual(games(), current)
  await assertTextFile(globalPath, active)
  const restarted = await restartPortable(first, { pageAt, maintenance })
  assert.deepEqual(games(), expected)
  const settled = status()
  assert.equal(settled.pending, false)
  assert.deepEqual(settled.planProgress?.items, [{ kind: 'config-home-games', key: 'global', source: 'portable', verified: true }])
  // 恢复目标只含首页设置，源文件及外观不属于发布范围。
  const settings = configFields(await readFile(globalPath, 'utf8'))
  assert.equal(settings.theme, 'light', '无关设置不随备份还原')
  await assertTextFile(newPath, damagedText)
  await assertTextFile(oldPath, older.packageText)
  await quit(restarted)
  console.log('通过：较新独立备份受损不能入待办；选择较早备份及独立恢复码，重启后原生回读旧值；无关设置和两个源文件保留。')
}

// 从真实导出目录读取成品，恢复码只能从完成对话框取得。
async function exportPortableSettings(first, env, home) {
  const folder = join(home, 'portable settings destination')
  await mkdir(folder, { mode: 0o700 }).catch(cause => {
    throw new Error('无法建立便携设置导出的私有目标目录', { cause })
  })
  // 取消真正的系统目录选择后应有可见回执，且不得留下包。
  await first.click('#portable-settings-export')
  await folderPicker(env)
  assert.match(await visible(first, '#portable-settings-status', '系统选择器取消回执'), /没有选定或写入文件/)
  const afterCancel = await readdir(folder)
  assert.deepEqual(afterCancel, [])
  await first.click('#portable-settings-export')
  await folderPicker(env, folder)
  // 恢复码只在生成成功以后由页面提供，不应藏在导出的包里。
  const code = await visible(first, `${modal} #portable-settings-backup-code`, '文件外单独显示的恢复码', '#portable-settings-status')
  assert.match(code, /^[a-f0-9]{64}$/)
  assert.match(await visible(first, `${modal} #portable-settings-dialog-help`, '分开保管提示'), /分开保管/)
  const files = await readdir(folder)
  assert.equal(files.length, 1)
  assert.match(files[0], /^ssmt4-settings-[0-9a-f-]{36}\.toml$/)
  const path = join(folder, files[0])
  const text = await readFile(path, 'utf8')
  assert.ok(!text.includes(code) && !text.includes(home), '恢复码和私人绝对路径不能进入备份')
  await assertPrivateFile(path)
  await first.click(`${modal} #portable-settings-cancel`)
  return { path, text, code }
}

export async function provePortableSettings(first, { env, home, pageAt, maintenance, quit, nativeCommand, capture, previewImage }) {
  const { one, two, games, status } = portableFixture(nativeCommand)
  await maintenance(first)
  const expected = games('select', one)
  const { path, text, code } = await exportPortableSettings(first, env, home)
  // 改变目的端设置，区分当前预览和传入的已验证投影。
  const current = games('select', two)
  assert.notDeepEqual(current, expected)
  nativeCommand(['ui-preferences', 'theme', 'light'])
  await openPackage(first, env, path)
  // 错误值只更改一个字符以触发认证失败，而不是长度检查。
  await verify(first, `${code[0] === 'f' ? 'e' : 'f'}${code.slice(1)}`)
  assert.match(await visible(first, `${modal} [role=alert]`, '错误恢复码被拒绝'), /无法验证此文件/)
  assert.equal(await first.run(`document.querySelector('${modal} #portable-settings-code').value`), '')
  await verify(first, code)
  const incoming = await visible(first, `${modal} #portable-settings-incoming`, '核验后的传入设置')
  assert.ok(incoming.includes(expected.ids.join(', ')))
  assert.match(incoming.split('\n').at(-1), new RegExp(`${one}$`))
  // 同一窗口还须呈现本机值，不能把传入预览错当设置已应用。
  const local = await visible(first, `${modal} #portable-settings-current`, '核验时本机设置')
  assert.ok(local.includes(current.ids.join(', ')))
  assert.match(local.split('\n').at(-1), new RegExp(`${two}$`))
  assert.ok((await first.run(`document.querySelector('${modal}').innerText`)).includes(packageSource(text)), '可见来源标识须来自已核验包')
  assert.equal(status().pending, false)
  assert.deepEqual(games(), current)
  // 截图采集的是未确认的差异；当前设置必须仍在原处。
  await capture(first, previewImage)
  await first.click(`${modal} #portable-settings-cancel`)
  assert.equal(status().pending, false)
  assert.deepEqual(games(), current)

  // 核验之后的外部业务写入使原授权过期；拒绝不得丢失新值。
  await openPackage(first, env, path)
  await verify(first, code)
  await visible(first, `${modal} #portable-settings-current`, '可确认的本机快照')
  const changed = games('select', one)
  await first.click(`${modal} #portable-settings-apply`)
  assert.match(await visible(first, '#portable-settings-status', '拒绝过期预览'), /重新选择及验证备份/)
  assert.equal(status().pending, false)
  assert.deepEqual(games(), changed)
  assert.deepEqual(games('select', two), current)

  // 重新核验当前目标后才允许排队，且不能提前显示回读成功。
  await openPackage(first, env, path)
  await verify(first, code)
  await first.click(`${modal} #portable-settings-apply`)
  assert.match(await visible(first, '#portable-settings-status', '已排队但未应用的提示'), /还原尚未应用/)
  assert.equal(status().pending, true)
  assert.deepEqual(games(), current)
  assert.equal(await first.run(`document.querySelector('#portable-settings-readback') !== null`), false)
  // 在新窗口里通过原生命令确认实际业务值，不仅检查计划消失。
  const restarted = await restartPortable(first, { pageAt, maintenance })
  assert.deepEqual(games(), expected)
  assert.equal(status().pending, false)
  const global = await readFile(join(home, '.SSMT4-Linux/config/global.conf'), 'utf8')
  assert.equal(configFields(global).theme, 'light', '无关设置不随备份还原')
  assert.ok(!global.includes(code))
  await quit(restarted)
  console.log('通过：真实窗口取消和导出、独立恢复码、当前与传入设置核验、确认重启后原生回读；无关设置保留。')
}
