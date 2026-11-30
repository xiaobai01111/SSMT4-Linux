// 此工厂也会被序列化到维护页，不能引用模块作用域内的值。
export function browserStorageProtocol() {
  function invalid() { return new Error('BROWSER_STORAGE_INVALID') }
  function sensitive() { return new Error('BROWSER_STORAGE_CREDENTIAL') }

  // 仅接受普通 JSON 记录，拒绝数组和带有自定义原型的对象。
  function object(value) {
    if (!value || Object.getPrototypeOf(value) !== Object.prototype) throw invalid()
    return value
  }

  function credentialKey(key) {
    const name = key.replace(/[^a-z0-9]/gi, '')
    return /(?:password|passwd|secret|privatekey|credentials?|apikey|token|authorization|cookie|auth|signature|sig|accesskey)$/i.test(name)
  }

  function credentialParameter(key) {
    return credentialKey(key) || /^(?:key|jwt|bearer|session|sessionid|awsaccesskeyid|x-amz-credential|x-goog-credential)$/i.test(key)
  }

  function credentialAddress(text) {
    const url = URL.parse(text)
    if (!url?.host) return false
    if (url.username || url.password) return true
    // 重定向和令牌刷新链接也可能把凭据放在片段而不是查询串。
    const fragment = new URLSearchParams(url.hash.slice(1))
    return [...url.searchParams.keys(), ...fragment.keys()].some(credentialParameter)
  }

  function credentialUrl(text) {
    return (text.match(/[a-z][a-z0-9+.-]*:\/\/[^\s'"<>]+/gi) ?? []).some(credentialAddress)
  }

  function normalized(value) {
    if (Array.isArray(value)) return value.map(normalized)
    if (!value || typeof value !== 'object') return value
    return Object.fromEntries(Object.keys(value).sort().map(key => [key, normalized(value[key])]))
  }

  function scrubRoles(record) {
    if (!record || !Object.hasOwn(record, 'needsConfiguration')) return record
    const { needsConfiguration: _, ...rest } = record
    return rest
  }

  // 角色只提示缺少凭据；现场保留的秘密不参与恢复版本的内容比较。
  function same(before, after) {
    return JSON.stringify(normalized(scrubRoles(before))) === JSON.stringify(normalized(scrubRoles(after)))
  }

  return { invalid, sensitive, object, credentialKey, credentialUrl, same }
}
