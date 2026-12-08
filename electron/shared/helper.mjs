import { accessSync, constants } from 'node:fs'
import { isAbsolute, join } from 'node:path'

export function helperPath(root) {
  // Rust 启动 Electron 时传入自身路径，支持非默认的 Cargo 目标目录。
  const host = process.env.SSMT4_HOST_BINARY
  // 安装包不能回退到源码构建产物或 PATH 中的同名助手。
  if (process.env.SSMT4_INSTALLED_LAUNCHER) {
    return host && isAbsolute(host) ? host : join(root, 'bin/ssmt4-linux')
  }
  return standaloneHelper(root, host)
}

function standaloneHelper(root, host) {
  const deployed = process.resourcesPath && join(process.resourcesPath, 'ssmt4-linux')
  const candidates = [
    host, deployed, join(root, 'bin/ssmt4-linux'), join(root, 'target/debug/ssmt4-linux'), join(root, 'target/release/ssmt4-linux'),
  ]
  // 单独打开 Electron 时优先选择随应用分发或在本项目构建的二进制。
  for (const path of candidates.filter(Boolean)) {
    try {
      accessSync(path, constants.X_OK)
      return path
    } catch (error) {
      if (!['ENOENT', 'ENOTDIR', 'EACCES'].includes(error.code)) throw error
    }
  }
  return 'SSMT4-Linux'
}
