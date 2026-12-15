import { validAppearanceValue } from '../../src/shared/appearance.ts'
import { downloadSnapshot, preferenceField, preferenceSnapshot, settingsBytes } from '../../src/shared/settings.ts'
import { requestNative } from '../transport/native.mjs'
import { authorizedFrame } from './frame.mjs'
import { bindNative, bindOperation, observeOperation } from './request.mjs'

const options = { timeout: 5000, maxBuffer: settingsBytes }
const preferenceCode = 'ELECTRON_PREFERENCES'

// 这些入口只允许无参数读取或单值保存。显式 undefined 也必须通过相应的写入校验。
function setting(args, input, event = 'save') {
  return { args, input, trace: { event, polling: event === 'read' } }
}

export function bindAutostart(contents, page, { root }) {
  bindNative(contents, page, {
    root, channel: 'ssmt4:autostart', module: 'autostart', code: preferenceCode, failure: 'AUTOSTART_IPC_FAILED',
    serial: true, options: { ...options, timeout: 8000 },
    // 未开启是实际开关值。仅不可用和拒绝回执跳过成功记账。
    skip: result => result === null || result?.errorCode === 'AUTOSTART_UNAVAILABLE',
    command(args) {
      if (!args.length) return setting(['ui-autostart'], undefined, 'read')
      if (args.length !== 1 || typeof args[0] !== 'boolean') return null
      return setting(['ui-autostart', args[0] ? 'enable' : 'disable'])
    },
  })
}

function tokenCommand(args) {
  const command = ['ui-preferences', 'github-token']
  if (!args.length) return setting(command, undefined, 'read')
  if (args.length !== 1) return null
  const [token] = args
  // null 明确清除。明文只能经标准输入交付，不能进入命令行和诊断字段。
  if (token === null) return setting([...command, 'clear'], undefined, 'clear')
  if (typeof token !== 'string' || !/^[A-Za-z0-9_-]{1,256}$/.test(token)) return null
  return setting([...command, 'save'], token)
}

export function bindGithubToken(contents, page, { root }) {
  bindNative(contents, page, {
    root, channel: 'ssmt4:github-token', module: 'github_token', code: preferenceCode,
    options, serial: true, command: tokenCommand, skip: () => false, failure: 'GITHUB_TOKEN_IPC_FAILED',
    // 只公开有无令牌，不允许把明文或原生输出转发到渲染器。
    reply(status) {
      if (typeof status !== 'boolean') throw new Error('GitHub 令牌助手回执无效')
      return status
    },
  })
}

// 原生错误有可用诊断时保留原文，否则只回传当前读写动作的错误标识。
function downloadCommand(args) {
  const failure = error => ({ message: error.native ? error.message : args.length ? 'DOWNLOAD_CONFIG_SAVE_FAILED' : 'DOWNLOAD_CONFIG_READ_FAILED' })
  if (!args.length) return { args: ['ui-download-config'], trace: { event: 'read', polling: true, failure } }
  if (args.length !== 1 || !downloadSnapshot(args[0])) return null
  // 按 UTF-8 字节计量完整正文，代理文本不作为命令行参数。
  const { proxy, ...limits } = args[0]
  const input = JSON.stringify({ limits, proxy })
  if (Buffer.byteLength(input) > settingsBytes) return null
  return { args: ['ui-download-config', 'save'], input, trace: { event: 'save', failure } }
}

export function bindDownloadConfig(contents, page, { root }) {
  bindNative(contents, page, {
    root, channel: 'ssmt4:download-config', module: 'download_config', code: 'DOWNLOAD_CONFIG',
    command: downloadCommand, options, quiet: true,
    reply(result) {
      if (!downloadSnapshot(result)) throw new Error('下载配置助手返回了无效的快照')
      return result
    },
  })
}

export async function accessPreferences(root, args, id) {
  return preferenceSnapshot(await requestNative(root, ['ui-preferences', ...args.map(String)], options, id))
}

export function bindPreferences(contents, page, { root, initial, access, previewTitlebarHeight }) {
  bindGithubToken(contents, page, { root })
  // 拖动只改当前窗口。和持久化通道一样，预览也须核对调用文档和数值范围。
  contents.ipc.on('ssmt4:preview-titlebar', (event, height) => {
    if (!authorizedFrame(contents, page, event)) return
    if (height !== null && !validAppearanceValue('titlebarHeight', height)) return
    void observeOperation(contents, {
      module: 'preferences', event: 'preview_titlebar', code: preferenceCode, polling: true,
      run: () => {
        previewTitlebarHeight(height)
        return true
      },
    })
  })
  bindOperation(contents, { page, channel: 'ssmt4:preferences', serial: true }, (_event, ...args) => {
    // 空参数读取快照。其余调用须恰好指定一个允许写入的键值对。
    if (args.length && !(args.length === 2 && preferenceField(args[0], args[1]))) return null
    // 失败回执只属于本次写入；队列继续接受后续读写。
    const saving = args.length > 0
    // 首次合法读取复用建窗时已应用的快照；先写入也会作废快照，刷新仍重新读盘。
    const startup = saving ? null : initial
    initial = null
    return {
      module: 'preferences', event: saving ? 'save' : 'read', code: preferenceCode, polling: !saving,
      failure: error => ({ message: error.native ? error.message : saving ? 'PREFERENCES_SAVE_FAILED' : 'PREFERENCES_READ_FAILED' }),
      run: id => startup ?? access(args, id),
    }
  })
}
