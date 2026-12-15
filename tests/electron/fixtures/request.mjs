import { runtimeQuery } from './native.mjs'

// 草稿和已保存档案由宿主补全相同的缺省值。
export function readLaunchRequest(profile) {
  return runtimeQuery('profile', { profile })
}
