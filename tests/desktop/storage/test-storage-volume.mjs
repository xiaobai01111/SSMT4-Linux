// 私有 HOME 中替换已经由宿主迁入的数据目录；检查真实窗口、替代目录及重连后的原件。
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdir, mkdtemp, readFile, readdir, rename, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { capture, pageDriver, until } from '../common/desktop-probe-cdp.mjs'
import { probeWindow } from '../common/desktop-probe-window.mjs'
import { displayServer, privateDisplay, probeEnvironment, stopProcess } from '../common/desktop-probe-display.mjs'
import { assertFileBytes, assertTextFile } from '../common/desktop-probe-files.mjs'

const root = fileURLToPath(new URL('../../../', import.meta.url))
const home = await mkdtemp(join(tmpdir(), 'ssmt4-volume-window-'))
const env = probeEnvironment(home, root)
const helper = args => execFileSync(env.SSMT4_HOST_BINARY, args, { cwd: root, env, input: '', encoding: 'utf8' })
const active = join(home, 'active'), original = join(home, 'original'), second = join(home, 'second')
const marker = 'belongs-to-another-directory'
const row = 'tr[data-kind="layout"][data-key="active"]'
let display, electron
try {
  helper([])
  // 先经真实宿主迁出数据，再更换同路径的文件身份。
  await mkdir(active, { mode: 0o700 })
  helper(['ui-storage', 'set', 'data', active])
  assert.equal(JSON.parse(helper(['storage-bootstrap'])).active.data, active)
  const config = await readFile(join(active, 'config/global.conf'))
  await rename(active, original)
  // 替代目录只放一个来源标记，任何未经请求的写入都可被检出。
  await mkdir(active, { mode: 0o700 })
  await writeFile(join(active, marker), marker, { mode: 0o600 })

  // 救援窗口也使用私有显示，不能依赖普通窗口的启动状态。
  display = await displayServer(env)
  env.DISPLAY = await privateDisplay(display)
  const { child, cdp } = await probeWindow(root, env)
  electron = child
  const target = await until(async () => (await cdp('Target.getTargets')).targetInfos.find(t => t.type === 'page' && t.url.startsWith('file:')), '救援窗口')
  const { sessionId } = await cdp('Target.attachToTarget', { targetId: target.targetId, flatten: true })
  const page = pageDriver(cdp, sessionId)
  await until(() => page.run('window.ssmt4Desktop?.recovery && !!document.querySelector("#data-recovery-startup + button")'), '临时档案中的异常处理入口')
  await page.click('#data-recovery-startup + button')
  await until(() => page.run(`!!document.querySelector('${row}') && !!document.querySelector('#metadata-check:enabled')`), '存储位置诊断')
  for (const selector of [`[data-recovery-group]:has(${row}) > button`, '[data-recovery-kind="layout"] > button']) {
    if (await page.run(`document.querySelector('${selector}').getAttribute('aria-expanded') === 'false'`)) await page.click(selector)
  }
  // 不同磁盘或同名目录都必须进入只读诊断，不能提供覆盖动作。
  await until(() => page.run(`(() => { const row = document.querySelector('${row}'); return row?.checkVisibility() && !row.querySelector('input') && /原位置现在是另一块磁盘|different drive or folder/.test(row.innerText) })()`), '可见、无覆盖操作的换卷说明')
  await until(() => page.run(`!document.querySelector('.el-notification.app-feedback')`), '处理页让出操作区')
  await page.run(`document.querySelector('${row}').scrollIntoView({block:'center',behavior:'instant'})`)
  await capture(page, process.argv[2])
  const replacement = await readdir(active)
  assert.deepEqual(replacement, [marker])
  // 归还真实目录后由用户重新检查；不能通过再次迁移改变当前卷绑定。
  try {
    await rename(active, second)
    await rename(original, active)
  } catch (cause) {
    throw new Error('无法在临时 HOME 接回原活动目录', { cause })
  }
  await page.click('#metadata-check')
  await until(() => page.run(`!!document.querySelector('${row} .status-success')`), '接回原目录后的重新校验')
  await assertFileBytes(join(active, 'config/global.conf'), config)
  const retained = await readdir(second)
  assert.deepEqual(retained, [marker])
  await assertTextFile(join(second, marker), marker)
  console.log('真实 Electron：错目录启动进入临时救援，拒绝写入；原目录归位后重新校验通过。')
} finally {
  // 显示仍供正在退出的窗口使用；最后再删除包含两份证据的 HOME。
  await stopProcess(electron)
  await stopProcess(display)
  await rm(home, { recursive: true, force: true })
}
