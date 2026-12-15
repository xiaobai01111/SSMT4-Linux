import { runtimeQuery } from './native.mjs'

// 组件检测与 Proton 选择共用宿主和 GUI 的登记信息。
export async function verifyGraphicsLayer(proton, kind, selection) {
  return runtimeQuery('graphics-check', { proton, kind, selection }) ?? undefined
}

export async function resolveProton(_root, settings, versions) {
  return runtimeQuery('proton', { settings, versions })
}
