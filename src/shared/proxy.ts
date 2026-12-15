// 表单即时提示不受支持的地址；保存时由 Rust 核验，地址只经私有标准输入传递。
export function validProxyAddress(value: unknown) {
  if (typeof value !== 'string' || value.length > 512) return false
  if (!/^https?:\/\/[a-z0-9._:[\]-]+\/?$/i.test(value) || /\s/.test(value)) return false
  return URL.canParse(value) && new URL(value).port !== '0'
}
