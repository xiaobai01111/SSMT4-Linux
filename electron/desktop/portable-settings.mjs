import { randomUUID } from 'node:crypto'
import { constants } from 'node:fs'
import { link, open, unlink } from 'node:fs/promises'
import { isAbsolute } from 'node:path'
import { bindOperation } from '../shared/business-ipc.mjs'
import { helperPath } from '../shared/helper.mjs'
import { executeNative, parseNativeReply } from '../shared/helper-error.mjs'
import { authorizedFrame, validGameId } from '../shared/ipc.mjs'

const channel = 'ssmt4:metadata:portable-settings'
const maxPackageBytes = 16 * 1024
const decoder = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true })
const code = /^[a-f0-9]{64}$/
const sourceId = /^[a-f0-9]{12}4[a-f0-9]{3}[89ab][a-f0-9]{15}$/
const uuid = /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/
const cancelled = { value: { status: 'cancelled' } }
const failed = { value: { status: 'failed' } }
const stale = { value: { status: 'stale' } }

function matches(value, pattern) {
  return typeof value === 'string' && pattern.test(value)
}

function choices(ids, selected) {
  return Array.isArray(ids) && ids.every(validGameId) && new Set(ids).size === ids.length
    && (ids.length ? ids.includes(selected) : selected === null)
}

// 打开时拒绝符号链接和特殊文件；非阻塞标志避免被替换为 FIFO 后挂住选择器。
async function readPackage(path) {
  const handle = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
  try {
    const info = await handle.stat()
    if (!info.isFile() || info.size < 1 || info.size > maxPackageBytes) return undefined
    // 只从已打开的文件读取，且即使文件变长也至多读一个额外字节来检测变化。
    const buffer = Buffer.allocUnsafe(info.size + 1)
    let length = 0
    while (length < buffer.length) {
      const { bytesRead } = await handle.read(buffer, length, buffer.length - length, length)
      if (!bytesRead) break
      length += bytesRead
    }
    // 即使长度没变，只要读取期间可见时间戳变化，也不能授予后续恢复权限。
    const after = await handle.stat()
    if (length !== info.size || after.size !== info.size || after.mtimeMs !== info.mtimeMs || after.ctimeMs !== info.ctimeMs) return undefined
    return decoder.decode(buffer.subarray(0, length))
  } finally {
    // 只读句柄关闭失败不改变已经读完的包或此前的读取失败。
    await handle.close().catch(() => {})
  }
}

async function publish(directory, packageText) {
  const id = randomUUID()
  const filename = `ssmt4-settings-${id}.json`
  // 两个相对位置都以选择时已打开的物理目录为根；不按路径重新打开目录。
  const anchor = `/proc/self/fd/${directory.fd}`
  const temp = `${anchor}/.ssmt4-settings-${id}`
  const handle = await open(temp, 'wx', 0o600)
  try {
    await handle.chmod(0o600)
    await handle.writeFile(packageText, 'utf8')
    await handle.sync()
    // 数据先落盘，再打开最终名称；用户不会看到只写了一部分的备份。
    await handle.close()
    // 链接完整文件；如果目标已经存在，不替换原件。
    await link(temp, `${anchor}/${filename}`)
  } finally {
    // 发布和删除暂存名独立；清理失败不能覆盖发布结果或更早的异常。
    await handle.close().catch(() => {})
    await unlink(temp).catch(() => {})
  }
  try {
    await directory.sync()
    return { status: 'saved', filename }
  } catch {
    // 名称已可见但不能保证掉电后的持久性，保留文件并单独报告。
    return { status: 'publishedUnsynced', filename }
  }
}

export function bindPortableSettings(window, page, { root, dialog, readOnly = false }) {
  const contents = window.webContents

  async function native(action, input) {
    // 即使原生失败，正文、恢复码、路径和 stderr 也不进入日志或页面错误。
    // 救援只能调用宿主明确交付的绝对路径，不能查 PATH 或使用工作树助手。
    const executable = readOnly ? process.env.SSMT4_HOST_BINARY : helperPath(root)
    if (readOnly && (!executable || !isAbsolute(executable))) throw new Error('原生救援助手不可用')
    const payload = input && JSON.stringify(input)
    const { stdout } = await executeNative(executable, ['ui-metadata', `portable-${action}`], {
      cwd: root, encoding: 'buffer', maxBuffer: 2 * maxPackageBytes, input: payload,
    })
    return parseNativeReply(decoder.decode(stdout))
  }

  let candidate, busy = false, document = 0, navigating = false
  // 候选授权与文档代次绑定；完整导航立即撤销，哈希路由仍属同一文档。
  function invalidate() {
    document++
    candidate = undefined
  }
  contents.on('did-start-navigation', (event, _url, samePage, mainFrame) => {
    if (!(event.isMainFrame ?? mainFrame) || (event.isSameDocument ?? event.isInPlace ?? samePage)) return
    navigating = true
    invalidate()
  })
  contents.on('did-navigate', () => { navigating = false })
  // 导航中止后旧页面可重选，但不能复用刚撤销的候选。
  contents.on('did-stop-loading', () => { navigating = false })
  contents.on('render-process-gone', invalidate)
  contents.once('destroyed', invalidate)

  async function choose(action, current) {
    candidate = undefined
    const exporting = action === 'export'
    const options = exporting ? { properties: ['openDirectory'] } : {
      properties: ['openFile'], filters: [{ name: 'SSMT4 JSON', extensions: ['json'] }],
    }
    const { canceled, filePaths } = await dialog.showOpenDialog(window, options)
    if (!current()) return null
    if (canceled) return cancelled
    if (filePaths.length !== 1 || !isAbsolute(filePaths[0])) return failed
    return exporting ? exportTo(filePaths[0], current) : selectPackage(filePaths[0], current)
  }

  async function selectPackage(path, current) {
    const packageText = await readPackage(path)
    if (!current()) return null
    if (!packageText) return failed
    // 只发给页面不透明标识，后续核验不重新按路径读取所选文件。
    candidate = { id: randomUUID(), packageText }
    return { value: { status: 'selected', id: candidate.id } }
  }

  async function exportTo(path, current) {
    const directory = await open(path, constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW)
    try {
      const { packageText, recoveryCode } = await native('export')
      if (!current()) return null
      // 只在回执完整时发布；恢复码不写进包文件。
      if (!matches(recoveryCode, code) || typeof packageText !== 'string' || !packageText || !packageText.isWellFormed()
        || Buffer.byteLength(packageText) > maxPackageBytes) return failed
      const result = await publish(directory, packageText)
      return current() ? { value: { ...result, recoveryCode } } : null
    } finally {
      await directory.close().catch(() => {})
    }
  }

  async function verify(recoveryCode, current) {
    // 核验失败也不能沿用上次成功得到的令牌。
    delete candidate.confirmed
    const { id, packageText } = candidate
    const result = await native(readOnly ? 'inspect' : 'preview', { packageText, recoveryCode })
    if (!current()) return null
    const { sourceId: source, homeGameIds, homeGameSelected } = result
    if (!matches(source, sourceId) || !choices(homeGameIds, homeGameSelected) || !homeGameIds.length) return failed
    const value = { status: 'preview', id, sourceId: source, homeGameIds, homeGameSelected, canApply: false,
      currentHomeGameIds: null, currentHomeGameSelected: null }
    if (!readOnly && !addConfirmation(value, result, recoveryCode)) return failed
    // 救援预览以及不可还原的预览不保留正文或恢复码。
    if (!value.canApply) candidate = undefined
    return { value }
  }

  function addConfirmation(value, { currentHomeGameIds, currentHomeGameSelected, previewToken }, recoveryCode) {
    if (!(currentHomeGameIds === null ? currentHomeGameSelected === null : choices(currentHomeGameIds, currentHomeGameSelected))
      || !(previewToken === null || matches(previewToken, code))) return false
    value.currentHomeGameIds = currentHomeGameIds
    value.currentHomeGameSelected = currentHomeGameSelected
    if (previewToken === null) return true
    // 当前设置不可读时，不能凭一条孤立的原生令牌允许覆盖。
    if (currentHomeGameIds === null) return false
    candidate.confirmed = { recoveryCode, previewToken }
    value.canApply = true
    return true
  }

  bindOperation(contents, { page, channel }, (event, action, ...args) => {
    const generation = document
    const current = () => !navigating && generation === document && !contents.isDestroyed() && authorizedFrame(contents, page, event)
    if (!current()) return null
    // 只读通道从分派处拒绝写入动作；非法参数在检查忙碌状态前返回。
    const chooses = (action === 'choose' || (!readOnly && action === 'export')) && args.length === 0
    const [id, recoveryCode] = args
    const verifies = action === 'verify' && args.length === 2 && matches(id, uuid) && matches(recoveryCode, code)
    const withId = (action === 'discard' || (!readOnly && action === 'apply')) && args.length === 1 && matches(id, uuid)
    if (!chooses && !verifies && !withId) return null
    if (busy) return failed
    if (action === 'discard') {
      if (candidate?.id === id) candidate = undefined
      return null
    }
    if (!chooses && candidate?.id !== id) return stale
    return {
      module: 'metadata', event: `portable-${action}`, code: 'ELECTRON_METADATA_PORTABLE_SETTINGS',
      // 主窗和救援窗使用同一套公开回复，不将错误提交给操作日志。
      skip: () => true,
      run: async () => {
        busy = true
        try {
          if (chooses) return await choose(action, current)
          if (verifies) return await verify(recoveryCode, current)
          if (!candidate.confirmed) return stale
          const { packageText, confirmed } = candidate
          // 一旦提交即消费确认，回执丢失或导览离开后也不得重放旧授权。
          candidate = undefined
          const result = await native('restore', { packageText, ...confirmed })
          return current() ? result?.queued === true ? { value: { status: 'queued' } } : stale : null
        } catch {
          return current() ? action === 'apply' ? stale : failed : null
        } finally {
          busy = false
        }
      },
    }
  })
}
