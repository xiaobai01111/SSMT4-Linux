import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import { mkdir, readdir, rename, stat } from 'node:fs/promises'
import { join } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { promisify } from 'node:util'
import { capture, until } from '../common/desktop-probe-cdp.mjs'
import { assertFileBytes, assertPrivateFile } from '../common/desktop-probe-files.mjs'

const execute = promisify(execFile)
const dialog = '#diagnostic-report-dialog:modal'
const preview = '#diagnostic-report-preview'
const save = '#diagnostic-report-save'

// 每次通过产品控件打开预览；保存必须比较同一次预览的正文。
async function openPreview(page) {
  await page.click(preview)
  return until(() => page.run(`document.querySelector('${dialog} #diagnostic-report-text')?.textContent`), '可见的完整报告预览')
}

// 系统选择器不是渲染器 DOM；只在本轮私有 X 显示器上查找模态子窗，不向开发者桌面注入按键。
export async function folderPicker(env, path) {
  const tool = async (...args) => (await execute('xdotool', args, { env, timeout: 5000 })).stdout.trim()
  const window = await until(async () => {
    const ids = await tool('search', '--onlyvisible', '--name', '.*')
    for (const id of ids.split('\n')) {
      const { stdout } = await execute('xprop', ['-id', id, '_NET_WM_WINDOW_TYPE', 'WM_TRANSIENT_FOR'], { env })
      if (stdout.includes('_NET_WM_WINDOW_TYPE_DIALOG') && /window id # 0x[1-9a-f]/i.test(stdout)) return id
    }
  }, '私有显示器上的原生文件选择器')
  await tool('windowsize', '--sync', window, '900', '600')
  await tool('windowfocus', '--sync', window)
  if (!path) return tool('key', 'Escape')
  await tool('key', 'ctrl+l')
  // GTK 动画结束后位置栏才稳定接收输入；选文件时同一动画也会遮住路径文字。
  await delay(300)
  await tool('key', 'ctrl+a')
  // 一次排入整段路径，避免 GTK 在键入中途补全 /tmp/ 并改写后续字符。
  await tool('type', '--delay', '0', '--clearmodifiers', path)
  // 等 GTK 完成位置补全，再点窗口实际大小对应的 Open。
  await delay(300)
  const geometry = await tool('getwindowgeometry', '--shell', window)
  const width = Number(/^WIDTH=(\d+)$/m.exec(geometry)?.[1])
  const height = Number(/^HEIGHT=(\d+)$/m.exec(geometry)?.[1])
  assert.ok(width >= 100 && height >= 100, '无法确定原生目录选择器的大小')
  await tool('mousemove', '--window', window, String(width - 50), String(height - 24), 'click', '1')
}

async function saveAndVerify(page, { env, folder }, { expected, language }) {
  // 同一目录保存两次，不能把旧语言的报告误认为本轮写入。
  const before = new Set(await readdir(folder))
  await page.click(save)
  await folderPicker(env, folder)
  const filename = await until(async () => {
    // 已收到反馈却没有新文件时揭示窗口的失败原因，不空等超时。
    const file = (await readdir(folder)).find(name => !before.has(name) && /^ssmt4-diagnostic-[0-9a-f-]{36}\.json$/.test(name))
    if (!file) {
      const message = await page.run(`document.querySelector('.el-notification.app-feedback, .el-message.app-feedback')?.innerText`)
      if (message) throw new Error(`未写入预期目录，窗口回执：${message}`)
    }
    return file
  }, '所选目录的新报告')
  const target = join(folder, filename)
  // 正文比较要保留末尾换行，模式位核对的是实际发布文件。
  await assertFileBytes(target, Buffer.from(expected), '文件必须与用户看到的 UTF-8 预览逐字节一致')
  await assertPrivateFile(target)
  const notice = language === 'en' ? `Diagnostic summary saved: ${filename}` : `已保存诊断摘要：${filename}`
  const noticeText = JSON.stringify(notice)
  await until(() => page.run(`Array.from(document.querySelectorAll('.el-notification.app-feedback')).some(node =>
    node.checkVisibility() && node.innerText.includes(${noticeText}))`), '真实写入后的本地化回执')
}

export async function proveDiagnosticReport(first, { env, home, start, pageAt, maintenance, quit, previewImage }) {
  const folder = join(home, 'report destination')
  const destination = { env, folder }
  await mkdir(folder, { mode: 0o700 }).catch(cause => {
    throw new Error('无法创建诊断报告的私有目标目录', { cause })
  })
  await maintenance(first)
  const initial = await openPreview(first)
  const receipt = JSON.parse(initial).receipt
  // 健康场景须有历史回执和非零业务计数，而非空占位报告。
  assert.equal(receipt.status, 'saved')
  assert.match(await first.run('document.querySelector("#diagnostic-report-receipt").innerText'), /不代表当前状态/)
  assert.ok(receipt.counts.some(row => row.count > 0), '正常会话须预览已有检查的实际计数')
  assert.ok(!initial.includes(home), '检查回执中的私人目录不能进入可导出正文')
  await capture(first, previewImage)
  // 取消应用预览和取消原生选择器是两个独立入口，都不得写盘。
  await first.click('#diagnostic-report-cancel')
  await until(() => first.run(`!document.querySelector('${dialog}')`), '取消后关闭预览')
  const afterPreviewCancel = await readdir(folder)
  assert.deepEqual(afterPreviewCancel, [])
  const text = await openPreview(first)
  await first.click(save)
  await folderPicker(env)
  await until(() => first.run(`!!document.querySelector('${dialog} ${save}:enabled')`), '取消系统选择器后可重新选择')
  const afterPickerCancel = await readdir(folder)
  assert.deepEqual(afterPickerCancel, [])
  await saveAndVerify(first, destination, { expected: text, language: 'zh-CN' })
  await quit(first)

  // 第二轮移走的是本用例的私有恢复库，不能因预览诊断摘要重新创建它。
  const metadata = join(home, '.SSMT4-Linux', 'Metadata')
  try {
    await execute(env.SSMT4_HOST_BINARY, ['ui-preferences', 'language', 'en'], { env })
    await rename(metadata, join(home, 'original-metadata'))
  } catch (cause) {
    throw new Error('无法建立英文会话的恢复库不可用夹具', { cause })
  }
  start()
  const second = await pageAt(1)
  // 恢复库失联仍允许导出脱敏摘要，但不凭空生成健康回执。
  await maintenance(second)
  const unavailable = await openPreview(second)
  const savedReceipt = JSON.parse(unavailable).receipt
  assert.deepEqual(savedReceipt, { status: 'unavailable' }, '无法核实已登记的恢复库，不应显示为空或健康')
  assert.match(await second.run('document.querySelector("#diagnostic-report-receipt").innerText'), /last check result could not be read/)
  assert.doesNotMatch(unavailable, /ssmt4-recovery-|original-metadata/)
  await saveAndVerify(second, destination, { expected: unavailable, language: 'en' })
  await quit(second)
  const activeMetadata = stat(metadata)
  await assert.rejects(activeMetadata, { code: 'ENOENT' })
  console.log('通过：中英文真实窗口预览、本地目录取消/确认与文件字节一致；恢复库不可用时仍可导出且不重建。')
}
