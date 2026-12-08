import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import { test } from 'node:test'
import { gameMediaScheme } from '../../library/game-media.mjs'
import { attachDiagnostics } from '../../shared/operation.mjs'
import { ipcWindow, nativeWorkspace } from '../fixtures/coverage-ipc.mjs'
import { dialog, shell } from '../fixtures/coverage-library-electron.mjs'

const fakeElectron = new URL('../fixtures/coverage-library-electron.mjs', import.meta.url).href
const source = { id: 'mirror', key: 'frozen-origin' }
const status = { sources: [source], local: { resources: {} }, localGames: {}, missing: false }
const serializedStatus = JSON.stringify(status)
// 宿主只接受用例列出的动作；脚本不会读取机器的版本库和镜像配置。
const script = `
  case "$1:$2" in
    ui-migoto:mods) cat ;;
    ui-migoto:mod-folder)
      test "$(cat)" = '{"game":"wwmi","task":"42","id":"package:coat"}'
      mkdir -p "$PWD/.Mod/coat"
      printf '{"path":"%s/.Mod/coat"}\\n' "$PWD" ;;
    ui-migoto:inspect-mod-assets|ui-migoto:open-mod-assets)
      target=$(cat)
      if test "$target" = '{"game":"wwmi","task":"43"}'; then
        printf '{"kind":"businessError","operationId":"%s","errorCode":"MOD_ASSETS_LEGACY_CONFLICT"}\\n' "$SSMT4_OPERATION_ID" >&2
        exit 1
      fi
      test "$target" = '{"game":"zzmi","task":"42"}'
      case "$2" in
        inspect-mod-assets) printf '{"path":"%s/ModDX12","exists":false,"entries":[]}\\n' "$PWD" ;;
        open-mod-assets) mkdir -p "$PWD/ModDX12"; printf '{"path":"%s/ModDX12"}\\n' "$PWD" ;;
      esac ;;
    ui-proton:import)
      test "$3" = '/tmp/Proton Selected'
      echo '{"path":"/tmp/Proton Selected"}' ;;
    ui-proton:local|ui-dxvk:local|ui-vkd3d:local)
      printf '{"versions":[{"id":"%s.fixture"}]}\\n' "\${1#ui-}" ;;
    ui-proton:forget) test "$3" = '/tmp/Proton Selected'; echo 'null' ;;
    ui-vkd3d:remote)
      if test "\${3:-}" = --refresh; then
        echo '[{"name":"保留目录","versions":[{"id":"new"}],"error":null}]'
      else
        echo '[{"name":"保留目录","versions":[{"id":"old"}],"error":"站点离线"}]'
      fi ;;
    ui-game-profile:open-prefix)
      test "$3" = wwmi
      echo '{"path":"/tmp/verified-prefix"}' ;;
    resource-update:edit-sources) echo '"/tmp/verified-sources.toml"' ;;
    resource-update:desktop-status) echo '${serializedStatus}' ;;
    *) exit 65 ;;
  esac
`

async function desktopLibrary(t) {
  const { root } = await nativeWorkspace(t, script)
  const view = ipcWindow(), protocols = new Map(), filters = [], log = [], diagnostics = []
  // 替身只接收 Electron session 的注册调用，解绑由被测窗口销毁事件触发。
  view.contents.session = {
    protocol: { handle: (scheme, handle) => protocols.set(scheme, handle), unhandle: scheme => protocols.delete(scheme) },
    webRequest: { onBeforeRequest: (...args) => filters.push(args) },
  }
  // 每个类别记录自己的操作事件，读取轮询另走桌面诊断通路。
  attachDiagnostics(view.contents, { electron: entry => diagnostics.push(entry) })
  const hook = registerHooks({ resolve(name, context, next) { return next(name === 'electron' ? fakeElectron : name, context) } })
  let bindDesktopLibrary
  try { ({ bindDesktopLibrary } = await import('../../library/bindings.mjs')) }
  finally { hook.deregister() }
  // 非 Electron 依赖照常加载；助手查找、参数分派与响应处理均未被替换。
  bindDesktopLibrary(view.window, view.page, { root, operations: module => (...event) => log.push([module, ...event]) })
  return { ...view, root, protocols, filters, log, diagnostics }
}

test('文件框针对游戏、Mod 目录、Mod 压缩包和 Proton 使用原生选项', async t => {
  const { invoke, window, log, diagnostics } = await desktopLibrary(t)
  const paths = ['/tmp/Game.exe', '/tmp/Mod folder', '/tmp/Mod archive.rar', '/tmp/Proton Selected']
  const picker = t.mock.method(dialog, 'showOpenDialog', () => ({ canceled: false, filePaths: [paths.shift()] }))
  assert.deepEqual(await invoke('ssmt4:choose-game-path', 'file'), { status: 'selected', path: '/tmp/Game.exe' })
  const mods = operation => ({ game: 'wwmi', task: '42', operation })
  // 只有打包导入限制扩展名；目录导入不应错用打开压缩包的对话框。
  const cases = [[{ kind: 'import', enabled: true }, '/tmp/Mod folder'], [{ kind: 'import-archive' }, '/tmp/Mod archive.rar']]
  for (const [operation, path] of cases) assert.deepEqual(await invoke('ssmt4:migoto', 'mods', mods(operation)), mods({ ...operation, path }))
  assert.deepEqual(await invoke('ssmt4:proton', 'import'), { value: { path: '/tmp/Proton Selected' } })
  // 选择器属于发出请求的主窗口，不能浮在无关桌面窗口上。
  assert.deepEqual(picker.mock.calls.map(call => call.arguments), [
    [window, { properties: ['openFile'] }], [window, { properties: ['openDirectory'] }],
    [window, { properties: ['openFile'], filters: [{ name: 'ZIP / 7z / RAR5', extensions: ['zip', '7z', 'rar'] }] }],
    [window, { properties: ['openDirectory'] }],
  ])
  assert.deepEqual(log, [])
  assert.deepEqual(diagnostics.filter(entry => entry.module === 'proton').map(entry => [entry.level, entry.event]), [['INFO', 'import']])
})

test('前缀与资源配置只将助手核实的路径交给系统打开', async t => {
  // 同一个窗口中核对两个系统打开入口，防止将资源路径错发给前缀通道。
  const { invoke, contents } = await desktopLibrary(t)
  const opener = t.mock.method(shell, 'openPath', async () => '')
  const profile = await invoke('ssmt4:game-profile', 'open-prefix', 'wwmi', '/tmp/rendered-draft')
  assert.deepEqual(profile, { value: { path: '/tmp/verified-prefix' } })
  const check = await invoke('ssmt4:resource-check', 'edit')
  assert.deepEqual(check.sources, [source])
  // 编辑路径和安装前缀分别由对应的助手解析，忽略页面草稿的本地路径。
  assert.deepEqual(opener.mock.calls.map(call => call.arguments), [['/tmp/verified-prefix'], ['/tmp/verified-sources.toml']])
  contents.mainFrame.url = 'file:///other/index.html'
  assert.equal(await invoke('ssmt4:resource-check', 'edit'), null)
  assert.equal(opener.mock.callCount(), 2)
})

test('Mod 文件夹只按当前安装的条目标识解析，系统拒绝打开时不得回报成功', async t => {
  const { invoke, root } = await desktopLibrary(t)
  const request = body => invoke('ssmt4:migoto', 'mod-folder', body)
  const opener = t.mock.method(shell, 'openPath', async () => '')
  const target = { game: 'wwmi', task: '42', id: 'package:coat' }
  // 就算页面给的是绝对路径，系统也只能接到助手为受管条目返回的目录。
  const injected = await request({ ...target, path: '/tmp/other' })
  const absolute = await request({ ...target, id: '/tmp/other' })
  assert.ok(injected.error)
  assert.ok(absolute.error)
  assert.equal(opener.mock.callCount(), 0)
  const path = `${root}/.Mod/coat`
  const opened = await request(target)
  assert.deepEqual(opened, { path })
  assert.deepEqual(opener.mock.calls[0].arguments, [path])
  opener.mock.mockImplementation(async () => 'no default file manager')
  const refused = await request(target)
  assert.match(refused.error, /系统文件管理器无法打开 Mod 目录/)
})

test('检查 Mod 资源不打开目录，显式打开只接受游戏和安装任务', async t => {
  const { invoke, root } = await desktopLibrary(t)
  const opener = t.mock.method(shell, 'openPath', async () => '')
  const target = { game: 'zzmi', task: '42' }, path = `${root}/ModDX12`
  // 页面不能用附加字段替换 Mod 根，也不能把检查请求升级为打开目录。
  for (const action of ['inspect-mod-assets', 'open-mod-assets']) {
    for (const body of [{ ...target, path: '/tmp/other' }, { ...target, task: 42 }, { ...target, open: true }]) {
      assert.ok((await invoke('ssmt4:migoto', action, body)).error)
    }
  }
  assert.deepEqual(await invoke('ssmt4:migoto', 'inspect-mod-assets', target), { path, exists: false, entries: [] })
  // 原生目录冲突保留错误码和诊断号，不退化成一般的打开失败。
  const legacy = await invoke('ssmt4:migoto', 'open-mod-assets', { game: 'wwmi', task: '43' })
  assert.equal(legacy.errorCode, 'MOD_ASSETS_LEGACY_CONFLICT')
  assert.ok(legacy.operationId)
  assert.equal(opener.mock.callCount(), 0)
  assert.deepEqual(await invoke('ssmt4:migoto', 'open-mod-assets', target), { path })
  assert.deepEqual(opener.mock.calls.map(call => call.arguments), [[path]])
})

test('各运行库隔离，远程故障保留旧目录并在恢复后解除抑制', async t => {
  // 各类别的本地回执含不同 ID，可发现互相串接的通道。
  const { invoke, diagnostics } = await desktopLibrary(t)
  for (const kind of ['proton', 'dxvk', 'vkd3d']) {
    assert.deepEqual(await invoke('ssmt4:' + kind, 'local'), { value: { versions: [{ id: kind + '.fixture' }] } })
  }
  assert.equal(await invoke('ssmt4:dxvk', 'import'), null)
  // 局部故障不覆盖旧版本列表；两次相同轮询引用同一个诊断。
  const { value: [family] } = await invoke('ssmt4:vkd3d', 'remote')
  assert.deepEqual(family.versions, [{ id: 'old' }])
  assert.deepEqual(await invoke('ssmt4:vkd3d', 'remote'), { value: [family] })
  assert.deepEqual(diagnostics.map(entry => [entry.level, entry.module]), [['ERROR', 'vkd3d']])
  assert.equal(family.error, `站点离线 [诊断 ${diagnostics[0].operationId}]`)
  // 显式刷新确认恢复；解除登记的空回执不同于取消导入。
  const { value } = await invoke('ssmt4:vkd3d', 'remote', '--refresh')
  assert.deepEqual(value, [{ name: '保留目录', versions: [{ id: 'new' }], error: null }])
  assert.deepEqual(await invoke('ssmt4:proton', 'forget', '/tmp/Proton Selected'), { value: null })
  assert.equal(diagnostics[0].event, diagnostics[1].event)
  assert.deepEqual(diagnostics.slice(1).map(entry => [entry.level, entry.module]), [['INFO', 'vkd3d'], ['INFO', 'proton']])
})

test('媒体协议仅接收主文档的图像请求，并随窗口释放', async t => {
  // 仅记录协议钩子，不创建实际浏览进程或访问机器图像。
  const { contents, filters, protocols } = await desktopLibrary(t)
  const [filter, allow] = filters[0]
  const details = { webContents: contents, frame: contents.mainFrame, resourceType: 'image' }
  // 同一个 URL 下的脚本和子框架不能借图片协议读取本机资源。
  allow(details, reply => assert.deepEqual(reply, { cancel: false }))
  allow({ ...details, resourceType: 'script' }, reply => assert.deepEqual(reply, { cancel: true }))
  allow({ ...details, frame: { ...details.frame } }, reply => assert.deepEqual(reply, { cancel: true }))
  assert.equal(protocols.has(gameMediaScheme), true)
  contents.emit('destroyed')
  assert.equal(protocols.has(gameMediaScheme), false)
  assert.deepEqual(filters[1], [filter, null])
})
