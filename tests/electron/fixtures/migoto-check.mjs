import { runtimeQuery } from './native.mjs'

// 独立调用也只转发快照，不选择导入器、解析报告或执行探测。
export async function checkMigoto(_root, { config, target, migoto, lockedPrefix }) {
  return runtimeQuery('migoto-check', { profile: config, target, migoto, lockedPrefix })
}

export async function verifyDx12Runtime({ files }, vulkan64) {
  return runtimeQuery('dx12-verify', { files, vulkan64 })
}
