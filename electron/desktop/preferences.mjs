import { executeNative as execute } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'
import { authorizedFrame } from '../shared/ipc.mjs'
import { operation } from '../shared/operation.mjs'
import { appearanceKeys, appearanceSnapshot, validAppearanceValue } from './appearance.mjs'
import { bindGithubToken } from './github-token.mjs'

const choices = new Map([
  ['closeToTray', [true, false]], ['confirmExit', [true, false]],
  ['checkUpdatesOnStart', [true, false]],
  ['theme', ['dark', 'light', 'system']],
  ['language', ['zh-CN', 'en']],
])

function allowed(key, value) {
  if (key === 'appearance') return value === 'default'
  return choices.get(key)?.includes(value) === true || validAppearanceValue(key, value)
}

// 桌面桥先校验每项的类型与范围，文件定位、锁和原子更新均沿用 Rust 配置层。
export async function accessPreferences(root, args, id) {
  const { stdout } = await execute(helperPath(root), ['ui-preferences', ...args.map(String)], { timeout: 5000, maxBuffer: 4096 }, id)
  // 助手版本不匹配时终止本次操作，防止把损坏的回执当成已保存的选择。
  const { theme, language, appearance, closeToTray, confirmExit, checkUpdatesOnStart } = JSON.parse(stdout)
  const complete = appearanceKeys.every(key => validAppearanceValue(key, appearance?.[key]))
  const flags = [closeToTray, confirmExit, checkUpdatesOnStart].every(flag => typeof flag === 'boolean')
  if (!flags || !allowed('theme', theme) || !allowed('language', language) || !complete) {
    throw new Error('配置助手返回了无法显示的界面偏好')
  }
  return { theme, language, closeToTray, confirmExit, checkUpdatesOnStart, appearance: appearanceSnapshot(appearance) }
}

export function bindPreferences(contents, page, { root, initial, access, previewTitlebarHeight }) {
  bindGithubToken(contents, page, { root })
  let pending = Promise.resolve()
  // 拖动只改当前窗口。和持久化通道一样，预览也须核对调用文档和数值范围。
  contents.ipc.on('ssmt4:preview-titlebar', (event, height) => {
    if (!authorizedFrame(contents, page, event)) return
    if (height !== null && !validAppearanceValue('titlebarHeight', height)) return
    try {
      previewTitlebarHeight(height)
    } catch (error) {
      void operation(contents, { module: 'preferences', event: 'preview_titlebar', code: 'ELECTRON_PREFERENCES' }, true).failure(error)
    }
  })
  contents.ipc.handle('ssmt4:preferences', (event, ...args) => {
    if (!authorizedFrame(contents, page, event)) return null
    // 空参数读取快照。其余调用须恰好指定一个允许写入的键值对。
    if (args.length && !(args.length === 2 && allowed(args[0], args[1]))) return null
    // 失败回执只属于本次写入；队列继续接受后续读写。
    const saving = args.length > 0
    // 首次合法读取复用建窗时已应用的快照；先写入也会作废快照，刷新仍重新读盘。
    const startup = saving ? null : initial
    initial = null
    const trace = operation(contents, { module: 'preferences', event: saving ? 'save' : 'read', code: 'ELECTRON_PREFERENCES' }, !saving)
    pending = pending.then(async () => trace.success(startup ?? await access(args, trace.id), true))
      .catch(error => trace.failure(error, { native: error.native, message: error.native ? error.message : (saving ? '保存界面偏好失败。' : '读取界面偏好失败。') }))
    return pending
  })
}
