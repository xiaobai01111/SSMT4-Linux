import { executeNative, parseNativeReply } from '../shared/helper-error.mjs'
import { helperPath } from '../shared/helper.mjs'
import { bindOperation } from '../shared/business-ipc.mjs'
import { authorizedFrame } from '../shared/ipc.mjs'

export function bindOnboarding(contents, page, { root, quit }) {
  function bind(channel, complete) {
    const action = complete ? 'complete' : 'read'
    const command = complete ? ['ui-onboarding', 'complete'] : ['ui-onboarding']
    const code = complete ? 'ONBOARDING_COMPLETE' : 'ONBOARDING_READ'
    const message = complete ? '完成初始化引导失败。' : '读取初始化状态失败。'
    // 参数不能来自页面；完成口和轮询口使用各自的诊断上下文。
    bindOperation(contents, { page, channel }, (_event, ...args) => {
      if (args.length) return null
      return {
        module: 'onboarding', event: action, code, polling: !complete, failure: message,
        run: async id => {
          const { stdout } = await executeNative(helperPath(root), command, { timeout: 5000, maxBuffer: 4096 }, id)
          const { status, version } = parseNativeReply(stdout)
          // 完成回执只认已提交状态；读取仍允许 V2 的初始状态。
          const valid = status === 'completed' || (!complete && status === 'started')
          if (!valid || typeof version !== 'string' || !version.trim()) throw new Error('初始化状态回执无效')
          return { status, version }
        },
      }
    })
  }
  // 首次加载和回读共用只读通道，只有结束按钮才显式请求写入。
  bind('ssmt4:onboarding', false)
  bind('ssmt4:onboarding-complete', true)
  // 「拒绝并退出」已是明确的退出选择；不提交引导状态，也不再弹窗询问。
  contents.ipc.on('ssmt4:onboarding-decline', event => {
    if (authorizedFrame(contents, page, event)) quit()
  })
}
