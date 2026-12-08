import { stripVTControlCharacters } from 'node:util'
import { browserStorageProtocol } from '../../../../src/shared/browser-storage/protocol.mjs'

export const hidden = '[REDACTED]'
const { credentialKey } = browserStorageProtocol()
// 运行时还要识别浏览器键表之外的命令行和 URL 凭据别名。
const credentialPart = /(?:^|[_-])(?:password|passwd|passphrase|pwd|auth|bearer|cookie|authorization|token|secret|credential|api[_-]?key|private[_-]?key|access[_-]?key|signed[_-]?url|session[_-]?id)(?:$|[_-])/i
const credentialParameter = /^(?:key|jwt|bearer|session|sessionid|awsaccesskeyid|x-amz-credential|x-goog-credential)$/i
const controls = /[\p{Cc}\p{Cf}\u2028\u2029]/u
// 去掉控制和零宽字符后再检查，不能用不可见字符绕过匹配。
const invisible = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u00ad\u061c\u200b-\u200f\u2028-\u202e\u2060-\u2069\ufeff]/gu
// 日志可能把凭据作为配置赋值或命令片段回显，两种字符边界均需检查。
const assignments = [
  /(?:^|[\s/\\(,;"'])([\w-]+)["']?[ \t]*[=:][ \t]*/g,
  /(?:^|[\s('"])(--?[\w-]+)[ \t]+/g,
]
const authText = /(?:^|[:=][ \t]*)[ \t]*(?:bearer|basic)[ \t]+([^\s'";,<>]+)/gi

export function cleanDiagnosticText(text) {
  return stripVTControlCharacters(text).replace(invisible, '')
}

export function credentialName(name) {
  // PWD 是 POSIX 当前目录；--pwd、DB_PWD 和独立的 PASS 才是凭据别名。
  return name !== 'PWD' && (credentialKey(name) || credentialPart.test(name) || /^(?:--?)?(?:(?:db|database)[_-])?pass$/i.test(name))
}

// 非法 percent 转义继续按原文检查，不让一处乱码屏蔽同一行的其它证据。
function decoded(text) {
  try { return decodeURIComponent(text) } catch { return text }
}

function rememberUserInfo(value, remember) {
  if (!value) return
  remember?.(value)
  remember?.(decoded(value))
}

function parameterCredentials(parameters, remember) {
  let found = false
  for (const [key, value] of parameters) {
    if (!credentialName(key) && !credentialParameter.test(key)) continue
    found = true
    remember?.(value)
  }
  return found
}

function urlCredentials(address, remember) {
  const url = URL.parse(address)
  // 只把带主机的 URL 当成链接，避免把普通协议文本当成一组参数。
  if (!url?.host) return false
  // 用户名和密码都可能被子进程以编码或明文形式回显。
  rememberUserInfo(url.username, remember)
  rememberUserInfo(url.password, remember)
  const fragment = new URLSearchParams(url.hash.slice(1).replace(/^[^?]*\?/, ''))
  // 查询与回调片段都可能有凭据；不因第一处命中而漏掉其它值。
  const queryMatch = parameterCredentials(url.searchParams, remember)
  const fragmentMatch = parameterCredentials(fragment, remember)
  return Boolean(url.username || url.password || queryMatch || fragmentMatch)
}

function inspectAssignments(text, pattern, remember) {
  let found = false
  for (const match of text.matchAll(pattern)) {
    if (!credentialName(match[1])) continue
    if (!remember) return true
    const value = text.slice(match.index + match[0].length).trimStart()
    // 既记整段，也记独立的引号值或词元，兼容不同组件的回显方式。
    remember(value)
    const token = /^(?:(["'])(.*?)\1|([^\s'";,<>]+))/.exec(value)
    remember(token?.[2] ?? token?.[3])
    found = true
  }
  return found
}

function inspectCredentials(text, remember) {
  let found = false
  for (const pattern of assignments) {
    found = inspectAssignments(text, pattern, remember) || found
    if (found && !remember) return true
  }
  for (const match of text.matchAll(authText)) {
    if (!remember) return true
    remember(match[1]); found = true
  }
  return inspectAddresses(text, remember) || found
}

function inspectAddresses(text, remember) {
  let found = false
  // 先发现原始值，再检查编码后的 URL 分隔符和参数名。
  for (const address of text.matchAll(/\b[a-z][a-z0-9+.-]*(?::|%3a)(?:\/|%2f){2}[^\s'"<>]+/gi)) {
    const value = address[0], plain = decoded(value)
    const encodedMatch = urlCredentials(value, remember)
    const decodedMatch = plain !== value && urlCredentials(plain, remember)
    if (encodedMatch || decodedMatch) found = true
    if (found && !remember) return true
  }
  return found
}

export function hasCredential(text) {
  return inspectCredentials(text) || (controls.test(text) && inspectCredentials(cleanDiagnosticText(text)))
}

function includesValue(text, value) {
  // 短值按独立回显匹配，避免把普通版本号或路径中的一个字符当成回显。
  if (value.length > 3) return text.includes(value)
  for (let start = text.indexOf(value); start !== -1; start = text.indexOf(value, start + 1)) {
    if (!/\w/.test(text.charAt(start - 1)) && !/\w/.test(text.charAt(start + value.length))) return true
  }
  return false
}

function collectArguments(command, displayLimit, remember) {
  const hiddenArguments = new Set()

  function mark(index) {
    if (index < displayLimit) hiddenArguments.add(index)
  }

  function rememberOption(option, index) {
    mark(index)
    if (option[3] !== undefined) return remember(option[3])
    const next = index + 1
    // 分离的选项值可能已超出显示范围，但仍须收集它的回显。
    if (next === command.length) return
    mark(next)
    remember(command[next])
  }

  // 识别整条真实 argv，包括 `--` 和显示页上限之后的内容；不改变真实参数。
  for (let index = 0; index < command.length; index++) {
    const arg = command[index]
    const clean = controls.test(arg) ? cleanDiagnosticText(arg) : arg
    const option = credentialOption(clean, index)
    if (option) rememberOption(option, index)
    if (inspectCredentials(clean, remember)) mark(index)
  }
  return hiddenArguments
}

function credentialOption(text, index) {
  // argv[0] 是程序，Windows 的斜线选项只在后续参数中识别。
  if (index === 0) return
  const option = /^(--?|\/)([a-z][\w-]*)(?:[=:]([\s\S]*))?$/i.exec(text)
  if (option && credentialName(option[1] === '/' ? option[2] : option[1] + option[2])) return option
}

function includesRememberedValue(text, values) {
  const clean = controls.test(text) ? cleanDiagnosticText(text) : text
  // 有效转义也可能隐藏先前收集的值；明文和解码视图都要检查。
  const plain = clean.includes('%') ? decoded(clean) : clean
  for (const secret of values) {
    if (includesValue(clean, secret) || (plain !== clean && includesValue(plain, secret))) return true
  }
  return false
}

export function publicValues(command, { env, keys }, displayLimit) {
  const values = new Set()
  let overflow = false
  function remember(value) {
    // 收集有界；溢出时保守隐藏非空正文，而不是只检查一份不完整的值集合。
    if (!value || overflow) return
    if (value.length > 2048) { overflow = true; return }
    for (const line of value.split(/[\r\n]+/)) {
      const secret = cleanDiagnosticText(line)
      if (secret) values.add(secret)
      if (values.size > 128) { overflow = true; return }
    }
  }
  const hiddenArguments = collectArguments(command, displayLimit, remember)
  // 仅学习快照选择的有效环境；不读取其余继承变量或用户文件。
  for (const key of keys) {
    if (!Object.hasOwn(env, key) || env[key] === undefined) continue
    const value = String(env[key])
    if (credentialName(key)) remember(value)
    inspectCredentials(controls.test(value) ? cleanDiagnosticText(value) : value, remember)
  }
  function isPrivate(text) {
    if (!text) return false
    if (overflow || hasCredential(text)) return true
    return values.size > 0 && includesRememberedValue(text, values)
  }
  return { hiddenArguments, isPrivate }
}
