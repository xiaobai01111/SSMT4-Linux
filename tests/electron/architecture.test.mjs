import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import test from 'node:test'

// 打包输出不是源码。目录约束同样适用于尚未加入 Git 的脚本和资源。
function files(root) {
  const result = []
  for (const item of readdirSync(root, { recursive: true, withFileTypes: true })) {
    const path = join(item.parentPath, item.name)
    if (item.isFile() && !path.startsWith('electron/build/')) result.push(path)
  }
  return result
}

test('前端路径不使用连字符，独立脚本和 Vue 脚本统一使用 TypeScript', () => {
  for (const file of files('src')) {
    // 同时检查每级目录、样式与数据文件的命名，保留 Vue 模板中的标准 HTML 属性。
    assert.doesNotMatch(file, /-/)
    if (/\.[cm]?[jt]sx?$/i.test(file)) assert.ok(file.endsWith('.ts'), file)
    if (!/\.(?:ts|vue)$/.test(file)) continue
    const source = readFileSync(file, 'utf8')
    assert.doesNotMatch(source, /['"](?:\.{1,2}\/|@\/|~\/)[^'"]+\.mjs['"]/, file)
    if (!file.endsWith('.vue')) continue
    for (const [tag] of source.matchAll(/<script\b[^>]*>/gi)) {
      assert.match(tag, /\blang=["']ts["']/, file)
    }
  }
})

test('Electron 只承载桥接模块，窗口、DOM、资源配置和测试有独立目录', () => {
  const bridge = files('electron')
  assert.ok(bridge.includes('electron/main.mjs'))
  assert.ok(bridge.includes('electron/preload.cjs'))
  for (const file of bridge) {
    assert.match(file, /^electron\/(?:main\.mjs|preload\.cjs|(?:ipc|transport)\/[\w/-]+\.mjs|entry\/[\w-]+\.[mc]js)$/)
    assert.doesNotMatch(file, /(?:^|\/)tests\/|\.test\./)
    // 允许接入已创建窗口的 webContents 和 IPC；控件及原生对话框均由前端管理。
    const source = readFileSync(file, 'utf8').replace(/^\s*\/\/.*$/gm, '')
    assert.doesNotMatch(source, /\b(?:document|BrowserWindow|Menu|Tray|Notification|nativeTheme|screen|dialog|shell|crashReporter)\b/, file)
    assert.doesNotMatch(source, /\.(?:loadURL|loadFile|flushStorageData|showOpenDialog|showMessageBox|setTitleBarOverlay|setMenu|openPath|openExternal|querySelector)\(/, file)
    // 原始原因、错误码、诊断号独立交付。桥自身的日志可以有正文，返回值不拼 UI 提示。
    assert.doesNotMatch(source, /\[(?:诊断|Diagnostic) |(?:error|failure|notice)\s*[:=]\s*['"][^'"]*[\p{Script=Han}]/u, file)
    assert.doesNotMatch(source, /node:fs\/promises|node:sqlite|\b(?:execSync|spawnSync|execFileSync|eval)\s*\(/, file)
  }
})

test('IPC 不持有窗口实例，传输层不依赖页面和 IPC 注册器', () => {
  for (const file of files('electron')) {
    const source = readFileSync(file, 'utf8').replace(/^\s*\/\/.*$/gm, '')
    // 只有预加载脚本可加载 Electron 并显式列出 IPC API，不能调用主进程窗口接口。
    if (file.endsWith('.cjs')) {
      assert.match(source, /^const \{ (?:contextBridge, )?ipcRenderer \} = require\('electron'\)/)
      assert.doesNotMatch(source, /node:|from\s+['"]|\.webContents\b/, file)
    } else {
      assert.doesNotMatch(source, /(?:\bfrom\s*|\bimport\s*\(?\s*|\brequire\s*\(\s*)['"]electron(?:\/[^'"]*)?['"]/, file)
    }
    if (file.startsWith('electron/ipc/')) {
      assert.doesNotMatch(source, /node:(?!path['"]|url['"])|\.webContents\b|src\/windows\/|\/entry\//, file)
      // IPC 只声明要传递的命令和数据，不能自行寻找、启动助手或解释进程输出。
      assert.doesNotMatch(source, /\b(?:helperPath|executeNative|parseNativeReply|SSMT4_HOST_BINARY)\b|transport\/helper\.mjs/, file)
      // 普通请求必须经过同一个主帧授权入口。日志写入和查看器有独立的配额及订阅协议。
      if (file !== 'electron/ipc/request.mjs' && !file.startsWith('electron/ipc/diagnostics/')) {
        assert.doesNotMatch(source, /\.ipc\.handle(?:Once)?\s*\(/, file)
      }
    }
    if (file.startsWith('electron/transport/')) {
      assert.doesNotMatch(source, /\/ipc\/|src\/windows\/|\.ipc\.|\.webContents\b|\/entry\//, file)
    }
  }
})

test('桥不写文件，原生进程与套接字只能由传输层接入', () => {
  for (const file of files('electron')) {
    const source = readFileSync(file, 'utf8')
    // 唯一同步输出是控制套接字的短回执。此描述符来自 Rust 并在发送前核实类型。
    const writes = Array.from(source.matchAll(/\bwriteSync\(([^,]+),/g), match => match[1])
    assert.deepEqual(writes, file === 'electron/transport/launcher.mjs' ? ['fd'] : [], file)
    assert.doesNotMatch(source, /\b(?:mkdir|unlink|rename|copyFile|writeFile|appendFile|createWriteStream)(?:Sync)?\s*\(/, file)
    if (!file.startsWith('electron/transport/')) assert.doesNotMatch(source, /node:(?:child_process|net|http|tls)/, file)
    // 维护入口只读取宿主交接的标准输入，不接收文件路径。
    if (file === 'electron/entry/browser-maintenance.mjs') assert.match(source, /createReadStream\(null, \{ fd: 0,/)
    else if (!['electron/transport/launcher.mjs', 'electron/transport/helper.mjs'].includes(file)) assert.doesNotMatch(source, /node:fs/, file)
  }
})

test('Electron 使用通用操作和不透明资源标识', () => {
  // 防止已迁移的资源名称重新成为通道、操作、下载端点或配置键。
  const resourceNames = /(?:^|[^a-z0-9])(?:3dmigoto|migoto|overtone|xxmi|wwmi|zzmi|zzmidx12|projectbunny|reshade|nexus|gamebanana|proton|dxvk|vkd3d|dx11|dx12)(?![a-z0-9])/im
  for (const file of files('electron')) {
    const source = readFileSync(file, 'utf8').replace(/^\s*\/\/.*$/gm, '')
    assert.doesNotMatch(source, resourceNames, file)
    assert.doesNotMatch(source, /\b(?:overtoneMods|enqueueMigoto|nexusToken|migotoCheck)\b/, file)
  }
})

test('Mod 管理预加载、IPC 和宿主白名单声明同一组操作', () => {
  const preload = readFileSync('electron/preload.cjs', 'utf8')
  const binder = readFileSync('electron/ipc/library/mod-management.mjs', 'utf8')
  const host = readFileSync('src-rust/desktop/business/request.rs', 'utf8')
  const preloadActions = new Set([...preload.matchAll(/ipcRenderer\.invoke\('ssmt4:mod-management', '([a-z-]+)'/g)].map(([, action]) => action))
  const lists = [...binder.matchAll(/const (?:queries|deployments|targets) = new Set\(\[([^\]]+)\]\)/g)]
  const unconditional = [...binder.matchAll(/if \(action === '([a-z-]+)'\) return true/g)].map(([, action]) => action)
  const ipcActions = new Set([...unconditional, ...lists.flatMap(([, values]) => fromQuotes(values))])
  const native = host.match(/^fn mod_management\([\s\S]+?^}/m)
  assert.ok(native)
  assert.match(host, /\("ui-mod-management", mod_management\)/)
  assert.match(binder, /requestNative\(root, \['ui-mod-management', action\]/)
  assert.deepEqual(preloadActions, ipcActions)
  assert.deepEqual(preloadActions, new Set(fromQuotes(native[0])))
})

function fromQuotes(source) {
  return [...source.matchAll(/['"]([a-z-]+)['"]/g)].map(([, value]) => value)
}

test('前端和 Rust 不从 Electron 引用数据、规则或运行脚本', () => {
  for (const file of [...files('src'), ...files('src-rust')]) {
    // Rust 的集成测试直接调用生产桥接器，检查范围只包括运行时代码。
    if (file.startsWith('src-rust/tests/') || !/\.(?:ts|vue|cjs|mjs|rs)$/.test(file)) continue
    const source = readFileSync(file, 'utf8')
    // 预加载器由窗口通过绝对路径交付给 Chromium，不作为模块导入。
    assert.doesNotMatch(source, /(?:from\s+|import\s*\(?|include_(?:str|bytes)!\()\s*['"][^'"]*\/electron\//, file)
    assert.doesNotMatch(source, /electron\/library\/game-runtime\//, file)
  }
})
