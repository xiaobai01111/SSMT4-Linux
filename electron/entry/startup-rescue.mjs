import { isAbsolute } from 'node:path'
import { fileURLToPath } from 'node:url'
import { failRescueWindow, startRescue } from '../../src/windows/startupRescue/window.ts'
import { bindOperation } from '../ipc/request.mjs'
import { watchWindowShutdown } from '../transport/launcher.mjs'
import { bindPortableSettings } from '../ipc/recovery/transfers.mjs'

function handshake(profile) {
  const [failures, build, expectedProfile, token] = JSON.parse(process.env.SSMT4_STARTUP_RESCUE)
  // 交接令牌只留在主进程，避免后续派生进程继承一次性凭据。
  delete process.env.SSMT4_STARTUP_RESCUE
  // 仅接受与本轮 Chromium 参数一致的隔离档案。
  if (!isAbsolute(profile) || expectedProfile !== profile
      || !/^[0-9a-f-]{36}$/.test(token) || typeof build !== 'string'
      || (failures !== null && (!Number.isSafeInteger(failures) || failures <= 0))) throw new Error('STARTUP_RESCUE_HANDOFF')
  return { failures, build, token }
}

function bindRescue(contents, page, { retry, isQuitting, chooseSettings }) {
  bindPortableSettings(contents, page, { root: fileURLToPath(new URL('../../', import.meta.url)), chooseSettings, readOnly: true })
  bindOperation(contents, { page, channel: 'ssmt4:startup-rescue:retry', denied: false }, (event, ...args) => {
    // 一般页面允许哈希路由，救援重试仍只认交接时指定的完整文档地址。
    if (isQuitting() || args.length || event.senderFrame.url !== page.href) return false
    return {
      module: 'desktop', event: 'startup-rescue-retry',
      // 救援不记录业务结果，预加载脚本只识别布尔回执。
      skip: () => true,
      onFailure: () => false,
      run: () => {
        retry()
        return true
      },
    }
  })
}

startRescue({
  handshake, watchWindowShutdown, bind: bindRescue,
  preload: fileURLToPath(new URL('./startup-rescue.cjs', import.meta.url)),
}).catch(failRescueWindow)
