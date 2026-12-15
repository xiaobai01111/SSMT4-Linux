// 全程使用探针自己的 HOME。先让用户正常关窗，再让同一份随包资源在下次启动时被占用。
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { readFile, readdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { capture, until } from '../common/desktop-probe-cdp.mjs'

const rows = '[data-recovery-kind="local-game-package"] tbody tr'

async function holdDirectory(directory) {
  const writer = spawn('flock', ['-xn', directory, 'sh', '-c', 'echo locked; cat >/dev/null'], { stdio: ['pipe', 'pipe', 'inherit'] })
  const ended = once(writer, 'exit')
  // 写者确实取得内核锁后才启动窗口；退出或断管不能冒充握手成功。
  await Promise.race([once(writer.stdout, 'data'), ended.then(() => { throw new Error('未能取得测试资源锁') })])
  return async () => { writer.stdin.end(); assert.deepEqual(await ended, [0, null]) }
}

// 遵从用户看到的展开状态，只有折叠的分组需要真实点击。
async function openRows(page) {
  for (const selector of ['[data-recovery-group="games"] > button', '[data-recovery-kind="local-game-package"] > button']) {
    const expanded = await until(() => page.run(`document.querySelector('${selector}')?.getAttribute('aria-expanded')`), '游戏清单分组')
    if (expanded === 'false') await page.click(selector)
  }
}

async function damageOnePackage(resource) {
  try {
    const games = join(resource, 'Game')
    const [folder] = (await readdir(games, { withFileTypes: true })).filter(entry => entry.isDirectory())
    const root = join(games, folder.name)
    const { id } = JSON.parse(await readFile(join(root, 'manifests/package.json'), 'utf8'))
    const path = join(root, 'sources.toml'), config = await readFile(path)
    // 将末尾换行换成空格：TOML 仍可解析，长度未变，只有这款游戏的交付摘要不同。
    assert.equal(config.at(-1), 10); config[config.length - 1] = 32
    await writeFile(path, config)
    return id
  } catch (cause) {
    throw new Error('无法构造隔离的单游戏摘要错误', { cause })
  }
}

export async function proveResourceBusy({ home, first, quit, start, pageAt, maintenance, images }) {
  await maintenance(first)
  // 只查看首启结果，不写业务数据；首页可操作先于浏览器握手，不能把提前退出当成正常关闭。
  await until(() => first.run(`!!document.querySelector('#metadata-check:enabled') && !!document.querySelector('${rows} .status-success')`), '首次启动的实际校验完成')
  assert.equal(await first.run('window.ssmt4Desktop.startupIssue'), false)
  await quit(first)
  const resource = join(home, '.SSMT4-Linux', 'resource')
  const release = await holdDirectory(resource)
  let page, count
  try {
    start(); page = await pageAt(1); await maintenance(page); await openRows(page)
    // 未读到原件时不能报差异，更不能在表格里提供覆盖操作。
    const waiting = `Array.from(document.querySelectorAll('${rows}'))`
    count = await until(() => page.run(`${waiting}.length > 1 && ${waiting}.every(r => r.querySelector('.status-info') && !r.querySelector('.detail-code, input') && !r.classList.contains('row--attention')) && ${waiting}.length`), '资源忙但不报告损坏或差异')
    assert.equal(await page.run('!!document.querySelector("#data-recovery-startup") || window.ssmt4Desktop.startupIssue || window.ssmt4Desktop.recovery'), false)
    assert.equal(await page.run('(async () => (await window.ssmt4Desktop.metadata.status()).value.interrupted)()'), false)
    await page.run(`document.querySelector('${rows}').scrollIntoView({block:'center',behavior:'instant'})`)
    await capture(page, images[0])
  } finally {
    await release()
  }
  // 不点击重新校验：已打开的页面应自己从待复查恢复为一致。
  await until(() => page.run(`document.querySelectorAll('${rows}').length === ${count} && document.querySelectorAll('${rows} .status-success').length === ${count}`), '释放写锁后自动复查所有游戏')
  const id = await damageOnePackage(resource)
  await page.click('#metadata-check')
  const affected = await until(() => page.run(`Array.from(document.querySelectorAll('${rows}')).filter(r => r.querySelector('.status-error')).map(r => r.dataset.key).join(',')`), '单个游戏交付摘要不符')
  assert.equal(affected, id)
  await openRows(page)
  await page.run(`document.querySelector('${rows} .status-error').scrollIntoView({block:'center',behavior:'instant'})`)
  await capture(page, images[1]); await quit(page)
  console.log(`通过：空 HOME 重开时 ${count} 款游戏等待资源；解锁后全部一致，真实摘要错误仅报告 ${id}。`)
}
