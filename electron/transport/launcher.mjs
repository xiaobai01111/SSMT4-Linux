import { accessSync, constants, fstatSync, writeSync } from 'node:fs'
import { Socket } from 'node:net'
import { resolve } from 'node:path'
import { helperPath } from './helper.mjs'

const windowFd = 'SSMT4_DESKTOP_WINDOW_FD'

export function hasDesktopSupervisor() {
  // 宿主同时交付双向日志套接字和两条匿名输出管道；不信任环境变量本身。
  if (process.env.SSMT4_LOG_SOCKET !== 'stdin') return false
  try { return fstatSync(0).isSocket() && fstatSync(1).isFIFO() && fstatSync(2).isFIFO() } catch (error) {
    if (error.code === 'EBADF') return false
    throw error
  }
}

export function watchWindowShutdown(quit) {
  // 描述符只交给当前窗口实例，不再让后续子进程从环境中读取。
  const fd = Number(process.env[windowFd])
  delete process.env[windowFd]
  if (!Number.isInteger(fd) || fd <= 4 || !fstatSync(fd).isSocket()) throw new Error('缺少窗口关闭套接字')
  const socket = new Socket({ fd, readable: true, writable: true, allowHalfOpen: true })
  socket.unref()
  // EOF 或错误不等同于授权关闭；只接受宿主发来的单字节请求。
  socket.once('error', () => socket.destroy())
  socket.once('data', request => {
    if (request.length === 1 && request[0] === 0x51) quit()
  })
  // 仅在已验证的继承套接字发送短控制帧。同步交付后窗口才可退出，不等待事件循环排空。
  function sendControl(frame) {
    if (socket.destroyed) throw new Error('窗口连接已断开')
    try {
      if (writeSync(fd, frame) !== Buffer.byteLength(frame)) throw new Error('短写')
    } catch (cause) {
      // 已发出的半帧不能与下一次重试拼接。
      socket.destroy()
      throw new Error('窗口回执发送失败', { cause })
    }
  }
  return {
    restart: () => sendControl('R'),
    closed: id => sendControl('C' + id),
    retry: token => sendControl('T' + token),
  }
}

function desktopExecutable(root) {
  const helper = helperPath(root)
  if (helper.includes('/')) return resolve(helper)
  // execve 不查 PATH；保留 helperPath 的系统安装回退。
  for (const directory of (process.env.PATH ?? '').split(':')) {
    const candidate = resolve(directory, helper)
    try {
      accessSync(candidate, constants.X_OK)
      return candidate
    } catch (error) {
      if (!['ENOENT', 'ENOTDIR', 'EACCES'].includes(error.code)) throw error
    }
  }
  throw new Error('找不到原生桌面启动器')
}

export function execDesktop(root) {
  if (!process.execve) throw new Error('此 Electron 不支持直接启动，请使用原生桌面启动器')
  const executable = desktopExecutable(root)
  const env = { ...process.env, SSMT4_ELECTRON: process.execPath }
  // 新宿主自行创建会话和日志通道，不能接管旧宿主的内部状态。
  const privateVariables = [
    'SSMT4_HOST_BINARY', 'SSMT4_LOG_SOCKET', 'SSMT4_RESTART_FILE', 'SSMT4_DOWNLOAD_SOCKET',
    'SSMT4_DESKTOP_BUSINESS', 'SSMT4_DESKTOP_PORT', windowFd, 'SSMT4_WORKTREE_RESOURCES', 'SSMT4_BROWSER_MAINTENANCE_PROFILE',
    'SSMT4_NATIVE_LOG_PIPE', 'SSMT4_OPERATION_ID', 'ELECTRON_RUN_AS_NODE', 'NODE_OPTIONS',
  ]
  for (const key of Object.keys(env)) {
    if (key.startsWith('SSMT4_METADATA_') || privateVariables.includes(key)) delete env[key]
  }
  // 保留 PID、工作目录和终端；不传递初次 Electron 的 Chromium 参数。
  process.execve(executable, [executable, 'desktop'], env)
}
