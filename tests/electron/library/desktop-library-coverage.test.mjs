import { windowPickers } from '../../../src/windows/pickers.ts'
import assert from 'node:assert/strict'
import { bindDesktopLibrary, gameMediaScheme } from '../../../electron/ipc/library/bindings.mjs'
import { test } from 'node:test'
import { attachDiagnostics } from '../../../electron/transport/log/operation.mjs'
import { ipcWindow, nativeWorkspace } from '../fixtures/coverage-ipc.mjs'
import { dialog, shell } from '../fixtures/coverage-library-electron.mjs'

const modOrigin = { session: 'library-fixture', origin: 'file://' }
const source = { id: 'mirror', key: 'frozen-origin' }
const status = { sources: [source], local: { resources: {} }, localGames: {}, missing: false }
const serializedStatus = JSON.stringify(status)
// 宿主只接受用例列出的动作；脚本不会读取机器的版本库和镜像配置。
// 旧助手可能只接收两个参数，组件助手另外带公开的库标识。
const script = `
  case "$1:$2:\${3-}" in
    ui-mod-management:mods:) cat ;;
    ui-mod-management:mod-folder:)
      test "$(cat)" = '{"game":"wwmi","task":"42","workspace":"dx11","id":"package:coat"}'
      mkdir -p "$PWD/Mod/DX11/Mods/.Mods/coat.disable"
      printf '{"path":"%s/Mod/DX11/Mods/.Mods/coat.disable"}\\n' "$PWD" ;;
    ui-mod-management:inspect-mod-assets:|ui-mod-management:open-mod-assets:)
      target=$(cat)
      if test "$target" = '{"game":"wwmi","task":"43","workspace":"dx11"}'; then
        printf '{"kind":"businessError","operationId":"%s","errorCode":"MOD_WORKSPACE_BODY_CONFLICT"}\\n' "$SSMT4_OPERATION_ID" >&2
        exit 1
      fi
      test "$target" = '{"game":"zzmi","task":"42","workspace":"dx12"}'
      case "$2" in
        inspect-mod-assets) printf '{"path":"%s/Mod/DX12/Mods","exists":false,"entries":[]}\\n' "$PWD" ;;
        open-mod-assets) mkdir -p "$PWD/Mod/DX12/Mods"; printf '{"path":"%s/Mod/DX12/Mods"}\\n' "$PWD" ;;
      esac ;;
    # 导入先取得宿主许可，拒绝的组件不会进入系统选择器。
    ui-versions:catalog:) echo '[{"id":"runtime-a","actions":["local","import"]}]' ;;
    ui-versions:runtime-a:can-import) echo 'true' ;;
    ui-versions:runtime-b:can-import)
      printf '{"kind":"businessError","operationId":"%s","errorCode":"VERSION_LIBRARY_UNSUPPORTED"}\\n' "$SSMT4_OPERATION_ID" >&2
      exit 1 ;;
    ui-versions:runtime-a:import)
      test "$4" = '/tmp/Proton Selected'
      echo '{"path":"/tmp/Proton Selected","added":true}' ;;
    ui-versions:runtime-a:local|ui-versions:runtime-b:local|ui-versions:runtime-c:local)
      printf '{"versions":[{"id":"%s.fixture"}]}\\n' "$2" ;;
    ui-versions:runtime-a:forget) test "$4" = '/tmp/Proton Selected'; echo 'null' ;;
    ui-versions:runtime-b:remote)
      echo '{"value":[{"error":null}],"references":["0"],"diagnostic":{"error":"错误关联"}}' ;;
    ui-versions:runtime-c:remote)
      if test "\${4:-}" = --refresh; then
        echo '{"value":[{"name":"保留目录","versions":[{"id":"new"}],"error":null}],"references":[],"diagnostic":null}'
      else
        echo '{"value":[{"name":"保留目录","versions":[{"id":"old"}],"error":"站点离线"}],"references":[0],"diagnostic":{"error":"站点离线"}}'
      fi ;;
    ui-game-profile:open-prefix:*)
      test "$3" = wwmi
      echo '{"path":"/tmp/verified-prefix"}' ;;
    resource-update:edit-sources:*) echo '"/tmp/verified-sources.toml"' ;;
    resource-update:desktop-read:*)
      # 首次读取无票据也必须以 EOF 结束。
      test -z "$(cat)"
      echo '{"value":${serializedStatus}}' ;;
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
  bindDesktopLibrary(view.contents, view.page, { root, browserContext: () => modOrigin, openPath: path => shell.openPath(path), pickers: windowPickers(dialog, view.window), operations: module => (...event) => log.push([module, ...event]) })
  return { ...view, root, protocols, filters, log, diagnostics }
}

test('文件框针对游戏、Mod 目录、Mod 压缩包和 Proton 使用原生选项', async t => {
  const { invoke, window, log, diagnostics } = await desktopLibrary(t)
  const paths = ['/tmp/Game.exe', '/tmp/Mod folder', '/tmp/Mod archive.rar', '/tmp/Proton Selected']
  const picker = t.mock.method(dialog, 'showOpenDialog', () => ({ canceled: false, filePaths: [paths.shift()] }))
  assert.deepEqual(await invoke('ssmt4:choose-game-path', 'file'), { status: 'selected', path: '/tmp/Game.exe' })
  const mods = operation => ({ game: 'wwmi', task: '42', workspace: 'dx11', operation })
  // 只有打包导入限制扩展名；目录导入不应错用打开压缩包的对话框。
  const cases = [[{ kind: 'import' }, '/tmp/Mod folder'], [{ kind: 'import-archive' }, '/tmp/Mod archive.rar']]
  for (const [operation, path] of cases) assert.deepEqual(await invoke('ssmt4:mod-management', 'mods', mods(operation)), mods({ ...operation, path, ...(operation.kind === 'import' ? modOrigin : {}) }))
  assert.deepEqual(await invoke('ssmt4:versions', 'runtime-a', 'import'), { value: { path: '/tmp/Proton Selected', added: true } })
  // 选择器属于发出请求的主窗口，不能浮在无关桌面窗口上。
  assert.deepEqual(picker.mock.calls.map(call => call.arguments), [
    [window, { properties: ['openFile'] }], [window, { properties: ['openDirectory'] }],
    [window, { properties: ['openFile'], filters: [{ name: 'ZIP / 7z / RAR5', extensions: ['zip', '7z', 'rar'] }] }],
    [window, { properties: ['openDirectory'] }],
  ])
  assert.deepEqual(log, [])
  assert.deepEqual(diagnostics.filter(entry => entry.module === 'runtime-a').map(entry => [entry.level, entry.event]), [['INFO', 'import']])
})

test('前缀与资源配置只将助手核实的路径交给系统打开', async t => {
  // 同一个窗口中核对两个系统打开入口，防止将资源路径错发给前缀通道。
  const { invoke, contents } = await desktopLibrary(t)
  const opener = t.mock.method(shell, 'openPath', async () => '')
  const profile = await invoke('ssmt4:game-profile', 'open-prefix', 'wwmi', '/tmp/rendered-draft')
  assert.deepEqual(profile, { value: { path: '/tmp/verified-prefix' } })
  // 编辑后的首次读取没有旧票据，助手仍会等到管道关闭再返回。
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
  const request = body => invoke('ssmt4:mod-management', 'mod-folder', body)
  const opener = t.mock.method(shell, 'openPath', async () => '')
  const target = { game: 'wwmi', task: '42', workspace: 'dx11', id: 'package:coat' }
  // 就算页面给的是绝对路径，系统也只能接到助手为受管条目返回的目录。
  const injected = await request({ ...target, path: '/tmp/other' })
  const absolute = await request({ ...target, id: '/tmp/other' })
  assert.ok(injected.error)
  assert.ok(absolute.error)
  assert.equal(opener.mock.callCount(), 0)
  const path = `${root}/Mod/DX11/Mods/.Mods/coat.disable`
  const opened = await request(target)
  assert.deepEqual(opened, { path })
  assert.deepEqual(opener.mock.calls[0].arguments, [path])
  opener.mock.mockImplementation(async () => 'no default file manager')
  const refused = await request(target)
  assert.equal(refused.error, 'MOD_DIRECTORY_OPEN_FAILED')
})

test('请求进入助手后替换原帧，资源编辑和前缀打开都不能触发系统动作', async t => {
  const { invoke, contents, diagnostics } = await desktopLibrary(t)
  const opener = t.mock.method(shell, 'openPath', async () => '')
  // 两个请求都要保留各自原始的主帧身份，不能在宿主返回时重新取当前主帧。
  const edit = invoke('ssmt4:resource-check', 'edit')
  const prefix = invoke('ssmt4:game-profile', 'open-prefix', 'wwmi', '/tmp/draft')
  // 先让两个队列进入助手，再用同地址的新主帧模拟原文档卸载。
  await Promise.resolve()
  contents.mainFrame = { ...contents.mainFrame }
  assert.equal(await edit, null)
  assert.deepEqual(await prefix, { error: 'GAME_PROFILE_UNAVAILABLE', errorCode: 'GAME_PROFILE_UNAVAILABLE' })
  assert.equal(opener.mock.callCount(), 0)
  assert.deepEqual(diagnostics, [])
})

test('检查 Mod 资源不打开目录，显式打开只接受游戏、任务和已知工作区', async t => {
  const { invoke, root } = await desktopLibrary(t)
  const opener = t.mock.method(shell, 'openPath', async () => '')
  const target = { game: 'zzmi', task: '42', workspace: 'dx12' }, path = `${root}/Mod/DX12/Mods`
  // 页面不能用附加字段替换 Mod 根，也不能把检查请求升级为打开目录。
  for (const action of ['inspect-mod-assets', 'open-mod-assets']) {
    for (const body of [{ game: target.game, task: target.task }, { ...target, workspace: '../Mods' },
      { ...target, path: '/tmp/other' }, { ...target, task: 42 }, { ...target, open: true }]) {
      assert.ok((await invoke('ssmt4:mod-management', action, body)).error)
    }
  }
  assert.deepEqual(await invoke('ssmt4:mod-management', 'inspect-mod-assets', target), { path, exists: false, entries: [] })
  // 原生目录冲突保留错误码和诊断号，不退化成一般的打开失败。
  const conflict = await invoke('ssmt4:mod-management', 'open-mod-assets', { game: 'wwmi', task: '43', workspace: 'dx11' })
  assert.equal(conflict.errorCode, 'MOD_WORKSPACE_BODY_CONFLICT')
  assert.ok(conflict.operationId)
  assert.equal(opener.mock.callCount(), 0)
  assert.deepEqual(await invoke('ssmt4:mod-management', 'open-mod-assets', target), { path })
  assert.deepEqual(opener.mock.calls.map(call => call.arguments), [[path]])
})

test('资源版本目录通过通用入口，只读列出宿主声明', async t => {
  const { invoke } = await desktopLibrary(t)
  assert.deepEqual(await invoke('ssmt4:versions', 'catalog'), { value: [{ id: 'runtime-a', actions: ['local', 'import'] }] })
  assert.equal(await invoke('ssmt4:versions', 'catalog', '/tmp/unexpected'), null)
})

test('本地 Mod 请求原样传输工作区标识', async t => {
  const { invoke } = await desktopLibrary(t)
  // 测试助手回显正文，真实宿主根据资源注册表校验加载器和工作区。
  for (const workspace of ['native-example', '../unknown', '/tmp/example']) {
    const target = { game: 'wwmi', task: '42', workspace, operation: { kind: 'list' } }
    assert.deepEqual(await invoke('ssmt4:mod-management', 'mods', target), target)
  }
})

test('各运行库隔离，远程故障保留旧目录并在恢复后解除抑制', async t => {
  // 各类别的本地回执含不同 ID，可发现互相串接的通道。
  const { invoke, diagnostics } = await desktopLibrary(t)
  for (const kind of ['runtime-a', 'runtime-b', 'runtime-c']) {
    assert.deepEqual(await invoke('ssmt4:versions', kind, 'local'), { value: { versions: [{ id: kind + '.fixture' }] } })
  }
  // 局部故障不覆盖旧版本列表；两次相同轮询引用同一个诊断。
  const { value: [family] } = await invoke('ssmt4:versions', 'runtime-c', 'remote')
  assert.deepEqual(family.versions, [{ id: 'old' }])
  assert.deepEqual(await invoke('ssmt4:versions', 'runtime-c', 'remote'), { value: [family] })
  assert.deepEqual(diagnostics.map(entry => [entry.level, entry.module]), [['ERROR', 'runtime-c']])
  assert.equal(family.error, '站点离线')
  assert.equal(family.operationId, diagnostics.find(entry => entry.module === 'runtime-c').operationId)
  // 显式刷新确认恢复；解除登记的空回执不同于取消导入。
  const { value } = await invoke('ssmt4:versions', 'runtime-c', 'remote', '--refresh')
  assert.deepEqual(value, [{ name: '保留目录', versions: [{ id: 'new' }], error: null }])
  assert.deepEqual(await invoke('ssmt4:versions', 'runtime-a', 'forget', '/tmp/Proton Selected'), { value: null })
  assert.equal(diagnostics[0].event, diagnostics[1].event)
  assert.deepEqual(diagnostics.slice(1).map(entry => [entry.level, entry.module]), [['INFO', 'runtime-c'], ['INFO', 'runtime-a']])
})

test('导入选择器只在宿主批准时打开，导航后不会交付选择结果', async t => {
  const { invoke, contents } = await desktopLibrary(t)
  const picked = Promise.withResolvers()
  const opened = Promise.withResolvers()
  const picker = t.mock.method(dialog, 'showOpenDialog', () => {
    opened.resolve()
    return picked.promise
  })
  // 路径只能来自选择器；语法正确的组件名仍需等真实宿主批准。
  assert.equal(await invoke('ssmt4:versions', 'runtime-a', 'import', '/tmp/page-path'), null)
  assert.equal(await invoke('ssmt4:versions', 'runtime-a\n', 'local'), null)
  const denied = await invoke('ssmt4:versions', 'runtime-b', 'import')
  assert.equal(denied.errorCode, 'VERSION_LIBRARY_UNSUPPORTED')
  assert.equal(picker.mock.callCount(), 0)

  // 更换为同地址的新主帧，确认选择的路径也不能交回旧文档。
  const importing = invoke('ssmt4:versions', 'runtime-a', 'import')
  await opened.promise
  contents.mainFrame = { ...contents.mainFrame }
  picked.resolve({ canceled: false, filePaths: ['/tmp/Proton Selected'] })
  assert.deepEqual(await importing, { value: null })
  assert.equal(picker.mock.callCount(), 1)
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

test('远程目录的诊断引用必须是实际错误项的整数下标', async t => {
  const { invoke, diagnostics } = await desktopLibrary(t)
  // 错误编号不能挂到正常项，格式错误的目录由外层通道报告一次。
  const reply = await invoke('ssmt4:versions', 'runtime-b', 'remote')
  assert.equal(reply.value, undefined)
  assert.equal(reply.errorCode, 'VERSION_LIBRARY_OPERATION_FAILED')
  assert.deepEqual(diagnostics.map(entry => entry.event), ['remote'])
  // 失败回执必须指向窗口实际收到的诊断，便于按操作号关联日志。
  assert.equal(reply.operationId, diagnostics[0].operationId)
})
