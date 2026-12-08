import { executeNative as execute } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'
import { bindOperation } from '../shared/business-ipc.mjs'
import rules from './limits.json' with { type: 'json' }

// 字段顺序也是原生 set 的位置参数顺序；超时以整秒数紧随全局速率。
const keys = ['activeTasks', 'connections', 'perFile', 'globalBytesPerSecond', 'networkTimeoutSeconds']
const ranges = Object.entries(rules.ranges)
const maxBytesPerSecond = BigInt(rules.globalBytesPerSecond.max)

function valid(values) {
  if (!values || Object.getPrototypeOf(values) !== Object.prototype || Object.keys(values).length !== keys.length) return false
  // 与 Rust 调度器使用相同的范围和跨字段约束；不为无效草稿启动助手。
  const { activeTasks, connections, globalBytesPerSecond } = values
  // 带宽不能经 JS number 中转：用户已有的 u64 配置可能超过可精确表示的整数范围。
  return ranges.every(([key, { min, max }]) => Number.isInteger(values[key]) && values[key] >= min && values[key] <= max)
    && activeTasks <= connections
    && typeof globalBytesPerSecond === 'string'
    && /^(0|[1-9][0-9]{0,19})$/.test(globalBytesPerSecond) && BigInt(globalBytesPerSecond) <= maxBytesPerSecond
}

async function runHelper(root, args, id) {
  // 参数顺序固定；只启动配置助手，不向正在运行的下载服务发送控制指令。
  const { stdout } = await execute(helperPath(root), ['ui-download-config', ...args], { timeout: 5000, maxBuffer: 4096 }, id)
  const result = JSON.parse(stdout)
  if (!valid(result)) throw new Error('下载配置助手返回了无效的快照')
  return result
}

export function bindDownloadConfig(contents, page, { root }) {
  bindOperation(contents, { page, channel: 'ssmt4:download-config' }, (_event, ...args) => {
    // 仅零参数代表读取。错误的保存请求不能退化为一次读取成功的回执。
    if (args.length && !(args.length === 1 && valid(args[0]))) return null
    const saving = args.length === 1
    return {
      module: 'download_config', event: saving ? 'save' : 'read', code: 'DOWNLOAD_CONFIG', polling: !saving, quiet: true,
      failure: error => ({ message: error.native ? error.message : (saving ? '保存下载配置失败。' : '读取下载配置失败。') }),
      run: id => runHelper(root, saving ? ['set', ...keys.map(key => String(args[0][key]))] : [], id),
    }
  })
}
