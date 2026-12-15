import { gameRuntimeDefaults as runtime } from '../../../src/shared/runtimeDeclarations.ts'
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdir, rename, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { dirname, isAbsolute, join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { app, BrowserWindow } from 'electron'
import { readBrowserSource } from '../../../src/windows/browserSource.ts'
import { browserStorageSource } from '../../../src/shared/browserStorage/records.ts'
import { webAddress } from '../../../src/shared/webAddress.ts'

// 专项启动命令提供一次性档案；禁止回落到真实 Electron 用户目录。
const profile = process.env.SSMT4_TEST_SOURCE_PROFILE
assert.ok(profile && isAbsolute(profile) && app.commandLine.getSwitchValue('user-data-dir') === profile)
app.setPath('userData', profile)
app.setPath('sessionData', profile)
app.on('window-all-closed', () => {})

// 夹具只在临时档案写入合成书签和偏好，避免接触实际用户内容。
const records = {
  bookmarks: { formatVersion: 1, links: [{ id: 7, name: 'Static fixture', url: 'https://example.org/static' }] },
  'mod-preferences': {
    formatVersion: 1,
    preferences: {
      defaultFilter: 'disabled', localSort: 'status', showModDetails: false, autoEnableOnImport: false,
      confirmBatchDisable: true, defaultRemoteSource: 'github', defaultRemoteSort: 'likes',
      autoEnableRemoteInstall: false, organizeByCategory: false,
    },
  },
}
const expected = { records, unreadable: [], credentials: [] }
const source = browserStorageSource(webAddress, runtime)
const snapshot = 'adapter.snapshot({ idb: indexedDB, local: () => localStorage })'
const execute = (owner, expression) => owner.executeJavaScript(`(async () => { const adapter = ${source}; ${expression} })()`)

// 同一档案先写入 file 来源，再让普通窗口留在回环来源。
async function checkFileSource() {
  const entry = join(profile, 'site/.output/public/index.html')
  try {
    await mkdir(dirname(entry), { recursive: true })
    await writeFile(entry, 'Static origin seed')
  } catch (cause) {
    throw new Error('无法准备临时 Chromium 静态入口', { cause })
  }
  const address = pathToFileURL(entry).href
  await app.whenReady()
  const window = new BrowserWindow({ show: false, webPreferences: { sandbox: true, contextIsolation: true, nodeIntegration: false } })
  const server = createServer((_request, response) => response.end('Current loopback page'))
  try {
    const owner = window.webContents
    await window.loadURL(address)
    await execute(owner, `
      const records = ${JSON.stringify(records)};
      await adapter.restoreBookmarks(indexedDB, { before: null, after: records.bookmarks });
      adapter.restoreLocal({ role: 'mod-preferences', before: null, after: records['mod-preferences'] }, localStorage);
    `)
    // 由内核分配监听端口，且只绑定回环网卡。
    await once(server.listen(0, '127.0.0.1'), 'listening')
    const loopback = `http://127.0.0.1:${server.address().port}/`
    await window.loadURL(loopback)
    // 当前回环来源确实没有种入的数据，成功不能来自普通窗口。
    assert.deepEqual(await execute(owner, `return ${snapshot};`), { records: {}, unreadable: [], credentials: [] })
    // 不让静态产物参与读取；若拦截不生效，目录中没有回退文档。
    await rename(entry, entry + '.seed')
    const receipt = await readBrowserSource({ owner, source: { address, storageKey: 'file:///' }, createWindow: options => new BrowserWindow(options) })
    assert.deepEqual(JSON.parse(receipt), expected)
    // 探测独占隐藏目标；普通窗口不应被导航到旧静态入口。
    assert.equal(owner.getURL(), loopback)
    await rename(entry + '.seed', entry)
    // 重新打开原入口核对内容没有被探测操作修改。
    await window.loadURL(address)
    assert.deepEqual(await execute(owner, `return ${snapshot};`), expected)
  } finally {
    server.close()
    window.destroy()
  }
}

checkFileSource().then(() => app.quit(), error => { console.error(error); app.exit(1) })
