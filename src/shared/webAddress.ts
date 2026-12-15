// 收藏与系统浏览器共用此规则，拒绝凭据、反斜杠和控制字符，避免显示的地址与实际目标不一致。
export function webAddress(value: unknown) {
  if (typeof value !== 'string' || !/^https?:\/\//i.test(value)) return null
  const address = URL.parse(value)
  if (!address || address.username || address.password || /[\\\u0000-\u001f\u007f]/.test(value)) return null
  return address.href
}

export function sameDocument(address: string, page: URL) {
  const actual = URL.parse(address)
  const expected = new URL(page)
  if (!actual) return false
  // Hash 路由在同一文档内切换。file URL 仍需核对完整文件路径。
  actual.hash = ''
  expected.hash = ''
  return actual.href === expected.href
}
