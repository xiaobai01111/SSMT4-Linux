const { contextBridge, ipcRenderer } = require('electron')

// 仅将宿主生成的会话标识交给页面，与 IPC 断开后的本地诊断关联。
const key = '--ssmt4-log-session='
const value = process.argv.find(arg => arg.startsWith(key))?.slice(key.length)
const sessionId = /^[\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/i.test(value ?? '') ? value : undefined
const recovery = process.argv.includes('--ssmt4-metadata-recovery')
const observeBrowser = !recovery && process.argv.includes('--ssmt4-observe-browser')
const develop = process.argv.includes('--ssmt4-desktop-dev')
const databaseReady = !process.argv.includes('--ssmt4-database-unavailable')

// 在隔离端转换有限的回执，主进程无需抛出会被 Electron 打印的处理器异常。
const diagnostics = new Map([
  ['unauthorized', 'LOG_FORWARD_UNAUTHORIZED'],
  ['invalid', 'LOG_FORWARD_INVALID'],
])

async function writeEvent(event) {
  let status
  try {
    status = await ipcRenderer.invoke('ssmt4:logging:write', event)
  } catch {
    // 页面卸载或 IPC 序列化失败也使用静态诊断，不回显底层异常。
    status = 'unavailable'
  }
  if (status === 'ok') return
  if (Array.isArray(event) && Number.isInteger(status?.accepted) && Number.isInteger(status?.dropped)) return status
  const message = diagnostics.get(status) ?? 'LOG_FORWARD_UNAVAILABLE'
  throw new Error(message)
}

// 单条与批量写入使用同一受控通道，主进程验证数量、来源及字段。
contextBridge.exposeInMainWorld('ssmt4Logging', {
  sessionId,
  write: writeEvent,
  writeBatch: writeEvent,
})

async function requestDiagnostics(channel, ...args) {
  const reply = await ipcRenderer.invoke(channel, ...args).catch(() => { throw new Error('DIAGNOSTICS_IPC_UNAVAILABLE') })
  if (typeof reply?.error === 'string') return reply
  return reply?.ok ? reply.value : null
}

// 设置页只有这三个固定动作；不会收到 ipcRenderer 或历史读取接口。
contextBridge.exposeInMainWorld('ssmt4Diagnostics', {
  async openViewer() {
    const result = await requestDiagnostics('ssmt4:diagnostics:open-viewer')
    // 打开动作成功不携带数值；测试与未来宿主的额外字段也不交给页面。
    return result === null || typeof result?.error === 'string' ? result : undefined
  },
  storagePolicy: view => view === 'form'
    ? requestDiagnostics('ssmt4:diagnostics:storage-policy', 'form')
    : requestDiagnostics('ssmt4:diagnostics:storage-policy'),
  setStoragePolicy: policy => requestDiagnostics('ssmt4:diagnostics:set-storage-policy', policy),
})

// 仅暴露本应用的界面偏好读写，主进程负责校验当前文档和允许的键值。
contextBridge.exposeInMainWorld('ssmt4Preferences', {
  read: () => ipcRenderer.invoke('ssmt4:preferences'),
  set: (key, value) => ipcRenderer.invoke('ssmt4:preferences', key, value),
  githubToken: (...args) => ipcRenderer.invoke('ssmt4:github-token', ...args),
  previewTitlebarHeight: height => ipcRenderer.send('ssmt4:preview-titlebar', height),
})

// 仅把登记好的函数交给页面。通道和动作在隔离环境里固定，保留所有实参供主进程校验。
function actions(channel, names, aliases = {}) {
  const methods = names.map(name => [name, name])
  return Object.fromEntries([...methods, ...Object.entries(aliases)].map(([name, action]) =>
    [name, (...args) => ipcRenderer.invoke(channel, action, ...args)]))
}

// 不暴露 Electron 事件本身。每个订阅只撤销自己注册的监听器。
function subscribe(channel) {
  return receive => {
    const listener = (_event, value) => receive(value)
    ipcRenderer.on(channel, listener)
    return () => ipcRenderer.removeListener(channel, listener)
  }
}

const metadata = {
  ...actions('ssmt4:metadata', ['status', 'check', 'plan', 'rebuild', 'cancel', 'history', 'restart'], {
    checkBrowserOffline: 'check-browser-offline', safeRepair: 'safe-repair', repairGameEvidence: 'repair-game-evidence',
    rebuildBrowserProfile: 'rebuild-browser-profile',
    ...(observeBrowser ? { checkBrowserSource: 'check-browser-source' } : {}),
  }),
  cancelCheck: (...args) => ipcRenderer.invoke('ssmt4:metadata:cancel-check', ...args),
  previewDiagnosticReport: async (...args) => args.length ? null : ipcRenderer.invoke('ssmt4:metadata:diagnostic-report', 'preview'),
  saveDiagnosticReport: async (...args) => args.length !== 1 ? null : ipcRenderer.invoke('ssmt4:metadata:diagnostic-report', 'save', args[0]),
  ...actions('ssmt4:metadata:portable-settings', [], {
    exportPortableSettings: 'export', choosePortableSettings: 'choose', verifyPortableSettings: 'verify',
    applyPortableSettings: 'apply', discardPortableSettings: 'discard',
  }),
}
const quit = () => ipcRenderer.send('ssmt4:quit')
// 无原档案观测授权时不调用 IPC；应用仍可使用现有的本地存储路径。
if (observeBrowser) contextBridge.exposeInMainWorld('ssmt4BrowserStorage', {
  request: (action, payload) => ipcRenderer.invoke('ssmt4:browser-storage', action, payload),
  onClose: subscribe('ssmt4:browser-storage:close'),
})

// 登录项属于桌面会话，浏览器页面只展示系统设置的可用状态。
contextBridge.exposeInMainWorld('ssmt4Desktop', {
  runtimeDeclarations: () => ipcRenderer.sendSync('ssmt4:runtime-declarations'),
  runtimeSnapshot: () => ipcRenderer.sendSync('ssmt4:runtime-declarations', 'modules'),
  recovery, databaseReady, metadata,
  startupIssue: process.argv.includes('--ssmt4-startup-issue'),
  runtimeUnavailable: process.argv.includes('--ssmt4-runtime-unavailable'),
  // 完成只由开发引导调用；多余参数不会被悄悄丢弃后执行写入。
  ...(develop && databaseReady ? {
    onboarding: () => ipcRenderer.invoke('ssmt4:onboarding'),
    completeOnboarding: async (...args) => args.length ? null : ipcRenderer.invoke('ssmt4:onboarding-complete'),
    declineOnboarding: () => ipcRenderer.send('ssmt4:onboarding-decline'),
  } : {}),
  // 仅是打开窗口时的提示；页面重载时重新读取资源状态，不用它授权恢复。
  resourceMissing: process.argv.includes('--ssmt4-resource-missing'),
  // 渲染器的实际沙盒状态只在 preload 可见，不能用主进程配置推断。
  rendererSandboxed: process.sandboxed === true,
  systemInfo: () => ipcRenderer.invoke('ssmt4:system-info'),
  systemDependencies: async (...args) => args.length ? null : ipcRenderer.invoke('ssmt4:system-dependencies'),
  // 游戏设置只选择路径，不复用会迁移目录或登记运行库的接口。
  chooseGamePath: kind => ipcRenderer.invoke('ssmt4:choose-game-path', kind),
  // 启动只接受游戏 ID，已保存的命令与环境由 Rust 读取；预览数据不能用来执行。
  gameProfiles: {
    read: id => ipcRenderer.invoke('ssmt4:game-profile', 'read', id),
    runtimeTokens: id => ipcRenderer.invoke('ssmt4:game-profile', 'runtime-tokens', id),
    importDraft: (id, source) => ipcRenderer.invoke('ssmt4:game-profile', 'import-draft', id, source),
    save: (id, json) => ipcRenderer.invoke('ssmt4:game-profile', 'save', id, json),
    patch: (id, json) => ipcRenderer.invoke('ssmt4:game-profile', 'patch', id, json),
    preview: (id, json) => ipcRenderer.invoke('ssmt4:game-profile', 'preview', id, json),
    loaderCheck: (id, json) => ipcRenderer.invoke('ssmt4:game-profile', 'loader-check', id, json),
    paths: (id, json) => ipcRenderer.invoke('ssmt4:game-profile', 'paths', id, json),
    launch: id => ipcRenderer.invoke('ssmt4:game-profile', 'launch', id),
    launchPublisher: (...args) => ipcRenderer.invoke('ssmt4:game-profile', 'launch-publisher', ...args),
    session: (...args) => ipcRenderer.invoke('ssmt4:game-profile', 'session', ...args),
    stop: (...args) => ipcRenderer.invoke('ssmt4:game-profile', 'stop', ...args),
    prefix: (action, id, path) => ipcRenderer.invoke('ssmt4:game-profile', action, id, path),
  },
  modManagement: {
    read: (...args) => ipcRenderer.invoke('ssmt4:mod-management', 'read', ...args),
    save: (...args) => ipcRenderer.invoke('ssmt4:mod-management', 'save', ...args),
    local: source => ipcRenderer.invoke('ssmt4:mod-management', 'local', { source }),
    releases: source => ipcRenderer.invoke('ssmt4:mod-management', 'releases', { source }),
    deploy: (importer, taskId, mode, packages) => ipcRenderer.invoke('ssmt4:mod-management', 'deploy', { importer, taskId, mode, packages }),
    undeploy: (importer, taskId, mode) => ipcRenderer.invoke('ssmt4:mod-management', 'undeploy', { importer, taskId, mode }),
    undeployRetired: (gameId, taskId, mode) => ipcRenderer.invoke('ssmt4:mod-management', 'undeploy-retired', { gameId, taskId, mode }),
    mods: (game, task, operation, workspace) => ipcRenderer.invoke('ssmt4:mod-management', 'mods', { game, task, workspace, operation }),
    openModFolder: (game, task, id, workspace) => ipcRenderer.invoke('ssmt4:mod-management', 'mod-folder', id === undefined ? { game, task, workspace } : { game, task, workspace, id }),
    inspectModAssets: (game, task, workspace) => ipcRenderer.invoke('ssmt4:mod-management', 'inspect-mod-assets', { game, task, workspace }),
    openModAssets: (game, task, workspace) => ipcRenderer.invoke('ssmt4:mod-management', 'open-mod-assets', { game, task, workspace }),
  },
  remoteMods: {
    sources: game => ipcRenderer.invoke('ssmt4:mod-management', 'remote-mods', { game, operation: { kind: 'sources' } }),
    catalog: (game, provider, query, page) => ipcRenderer.invoke('ssmt4:mod-management', 'remote-mods', { game, operation: { kind: 'catalog', provider, query, page } }),
    description: (game, provider, item) => ipcRenderer.invoke('ssmt4:mod-management', 'remote-mods', { game, operation: { kind: 'description', provider, item } }),
    details: (game, provider, item) => ipcRenderer.invoke('ssmt4:mod-management', 'remote-mods', { game, operation: { kind: 'details', provider, item } }),
    credential: (game, provider, token) => ipcRenderer.invoke('ssmt4:mod-management', 'remote-mods', { game, operation: token === null ? { kind: 'clear-credential', provider } : { kind: 'save-credential', provider, token } }),
  },
  homeGames: (...args) => ipcRenderer.invoke('ssmt4:home-games', ...args),
  gameResources: {
    list: () => ipcRenderer.invoke('ssmt4:game-resources'),
    artwork: (id, role) => ipcRenderer.invoke('ssmt4:game-resources', id, role),
  },
  quit,
  openWebLink: url => ipcRenderer.invoke('ssmt4:open-web-link', url),
  autostart: (...args) => ipcRenderer.invoke('ssmt4:autostart', ...args),
  // 只传目录类别和动作，实际文件路径由原生选择器提供。
  storage: (...args) => ipcRenderer.invoke('ssmt4:storage', ...args),
  // 页面只能请求检测或确认更新，提交号保存在已核验来源的窗口主进程中。
  resourceCheck: (...args) => ipcRenderer.invoke('ssmt4:resource-check', ...args),
  runtimeUpdates: action => ipcRenderer.invoke('ssmt4:resource-check', 'runtime-' + action),
  onResourceProgress: subscribe('ssmt4:resource-progress'),
  versionCheck: (...args) => ipcRenderer.invoke('ssmt4:version-check', ...args),
  // 下载限额只写全局配置，由下一次启动的宿主读取；不能用这个通道控制当前任务。
  downloadConfig: {
    read: () => ipcRenderer.invoke('ssmt4:download-config'),
    save: limits => ipcRenderer.invoke('ssmt4:download-config', limits),
  },
  // 缓存 API 仅暴露单项能力。保留实参数量，让主进程拒绝误传的本机路径或多余字段。
  cache: actions('ssmt4:cache', [], {
    scan: 'cacheScan', status: 'cacheStatus', summary: 'cacheSummary', page: 'cachePage', members: 'cacheMembers',
    policy: 'cachePolicy', savePolicy: 'cacheSavePolicy', cleanSafe: 'cacheCleanSafe', cleanStatus: 'cacheCleanStatus',
    cleanPage: 'cacheCleanPage', preview: 'cachePreview', previewAdd: 'cachePreviewAdd', cleanConfirm: 'cacheCleanConfirm',
    autoStatus: 'cacheAutoStatus',
  }),
  gameVerification: actions('ssmt4:game-verification', [], { start: 'verifyGame', status: 'gameVerificationStatus' }),
  downloads: {
    ...actions('ssmt4:downloads', [
      'enqueue', 'enqueueLoaderRelease', 'enqueueRemoteMod', 'gameStatus', 'enqueueGame',
      'bindGameDirectory', 'forgetGameDirectory', 'checkGameDirectoryUpdate', 'applyGameDirectoryUpdate', 'gameDirectoryUpdateFiles',
      'repairPreview', 'repairApply', 'repairCancel', 'repairFiles', 'enqueueLauncherInstaller',
      'previewRules', 'applyRules', 'restoreRules', 'verifyGame', 'uninstallGame', 'installerDetails', 'confirmInstaller',
      'clearHistory', 'get', 'pause', 'resume', 'cancel',
    ]),
    // 第一页省略游标，后续分页原样转交文本编号。
    list: (scope, cursor) => cursor === undefined ? ipcRenderer.invoke('ssmt4:downloads', 'list', scope)
      : ipcRenderer.invoke('ssmt4:downloads', 'list', scope, cursor),
  },
  // 资源声明决定支持哪些操作。导入路径只由主进程选择，不能作为窗口实参。
  versions: {
    catalog: () => ipcRenderer.invoke('ssmt4:versions', 'catalog'),
    remote: (kind, force = false) => force === true
      ? ipcRenderer.invoke('ssmt4:versions', kind, 'remote', '--refresh')
      : ipcRenderer.invoke('ssmt4:versions', kind, 'remote'),
    local: kind => ipcRenderer.invoke('ssmt4:versions', kind, 'local'),
    remove: (kind, id) => ipcRenderer.invoke('ssmt4:versions', kind, 'remove', id),
    importInstalled: kind => ipcRenderer.invoke('ssmt4:versions', kind, 'import'),
    forget: (kind, path) => ipcRenderer.invoke('ssmt4:versions', kind, 'forget', path),
  },
})
