import { executeNative } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'
import { authorizedFrame } from '../shared/ipc.mjs'
import { operation } from '../shared/operation.mjs'

export function bindOnboarding(contents, page, root) {
  function bind(channel, complete) {
    const action = complete ? 'complete' : 'read'
    const command = complete ? ['ui-onboarding', 'complete'] : ['ui-onboarding']
    const code = complete ? 'ONBOARDING_COMPLETE' : 'ONBOARDING_READ'
    const message = complete ? '完成初始化引导失败。' : '读取初始化状态失败。'
    // 参数不能来自页面；完成口和轮询口使用各自的诊断上下文。
    contents.ipc.handle(channel, async (event, ...args) => {
      if (!authorizedFrame(contents, page, event) || args.length) return null
      const trace = operation(contents, { module: 'onboarding', event: action, code }, !complete)
      try {
        const { stdout } = await executeNative(helperPath(root), command, { timeout: 5000, maxBuffer: 4096 }, trace.id)
        const { status, version } = JSON.parse(stdout)
        // 完成回执只认已提交状态；读取仍允许 V2 的初始状态。
        const valid = status === 'completed' || (!complete && status === 'started')
        if (!valid || typeof version !== 'string' || !version.trim()) throw new Error('初始化状态回执无效')
        return trace.success({ status, version })
      } catch (error) {
        return trace.failure(error, { native: error.native, message })
      }
    })
  }
  // 首次加载和回读共用只读通道，只有结束按钮才显式请求写入。
  bind('ssmt4:onboarding', false)
  bind('ssmt4:onboarding-complete', true)
}
