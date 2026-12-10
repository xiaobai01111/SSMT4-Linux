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
  ['unauthorized', '日志调用来自未授权的页面'],
  ['invalid', '前端日志字段无效或过长'],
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
  const message = diagnostics.get(status) ?? '前端日志转发失败'
  throw new Error(message)
}

// 单条与批量写入使用同一受控通道，主进程验证数量、来源及字段。
contextBridge.exposeInMainWorld('ssmt4Logging', {
  sessionId,
  write: writeEvent,
  writeBatch: writeEvent,
})

async function requestDiagnostics(channel, message, ...args) {
  const reply = await ipcRenderer.invoke(channel, ...args).catch(() => { throw new Error(message) })
  if (typeof reply?.error === 'string') return reply
  return reply?.ok ? reply.value : null
}

// 设置页只有这三个固定动作；不会收到 ipcRenderer 或历史读取接口。
contextBridge.exposeInMainWorld('ssmt4Diagnostics', {
  async openViewer() {
    const result = await requestDiagnostics('ssmt4:diagnostics:open-viewer', '无法打开日志窗口')
    // 打开动作成功不携带数值；测试与未来宿主的额外字段也不交给页面。
    return result === null || typeof result?.error === 'string' ? result : undefined
  },
  storagePolicy: () => requestDiagnostics('ssmt4:diagnostics:storage-policy', '无法读取日志存储设置'),
  setStoragePolicy: policy => requestDiagnostics('ssmt4:diagnostics:set-storage-policy', '无法保存日志存储设置', policy),
})

// 仅暴露本应用的界面偏好读写，主进程负责校验当前文档和允许的键值。
contextBridge.exposeInMainWorld('ssmt4Preferences', {
  read: () => ipcRenderer.invoke('ssmt4:preferences'),
  set: (key, value) => ipcRenderer.invoke('ssmt4:preferences', key, value),
  githubToken: (...args) => ipcRenderer.invoke('ssmt4:github-token', ...args),
  previewTitlebarHeight: height => ipcRenderer.send('ssmt4:preview-titlebar', height),
})

// 只接受预加载本身指定的通道，页面不能选择任意 IPC 目标。
function versions(kind) {
  const channel = 'ssmt4:' + kind
  return {
    remote: (force = false) => force === true
      ? ipcRenderer.invoke(channel, 'remote', '--refresh')
      : ipcRenderer.invoke(channel, 'remote'),
    local: () => ipcRenderer.invoke(channel, 'local'),
    remove: id => ipcRenderer.invoke(channel, 'remove', id),
  }
}

const metadata = {
  status: () => ipcRenderer.invoke('ssmt4:metadata', 'status'),
  check: (...args) => ipcRenderer.invoke('ssmt4:metadata', 'check', ...args),
  checkBrowserOffline: (...args) => ipcRenderer.invoke('ssmt4:metadata', 'check-browser-offline', ...args),
  ...(observeBrowser ? {
    checkBrowserSource: (...args) => ipcRenderer.invoke('ssmt4:metadata', 'check-browser-source', ...args),
  } : {}),
  cancelCheck: (...args) => ipcRenderer.invoke('ssmt4:metadata:cancel-check', ...args),
  safeRepair: (...args) => ipcRenderer.invoke('ssmt4:metadata', 'safe-repair', ...args),
  repairGameEvidence: (...args) => ipcRenderer.invoke('ssmt4:metadata', 'repair-game-evidence', ...args),
  plan: selection => ipcRenderer.invoke('ssmt4:metadata', 'plan', selection),
  // 将多余参数保留给主进程的精确校验，不能丢弃后误执行恢复写入。
  rebuild: (...args) => ipcRenderer.invoke('ssmt4:metadata', 'rebuild', ...args),
  rebuildBrowserProfile: (...args) => ipcRenderer.invoke('ssmt4:metadata', 'rebuild-browser-profile', ...args),
  cancel: () => ipcRenderer.invoke('ssmt4:metadata', 'cancel'),
  history: (...args) => ipcRenderer.invoke('ssmt4:metadata', 'history', ...args),
  restart: () => ipcRenderer.invoke('ssmt4:metadata', 'restart'),
  previewDiagnosticReport: async (...args) => args.length ? null : ipcRenderer.invoke('ssmt4:metadata:diagnostic-report', 'preview'),
  saveDiagnosticReport: async (...args) => args.length !== 1 ? null : ipcRenderer.invoke('ssmt4:metadata:diagnostic-report', 'save', args[0]),
  exportPortableSettings: (...args) => ipcRenderer.invoke('ssmt4:metadata:portable-settings', 'export', ...args),
  choosePortableSettings: (...args) => ipcRenderer.invoke('ssmt4:metadata:portable-settings', 'choose', ...args),
  verifyPortableSettings: (...args) => ipcRenderer.invoke('ssmt4:metadata:portable-settings', 'verify', ...args),
  applyPortableSettings: (...args) => ipcRenderer.invoke('ssmt4:metadata:portable-settings', 'apply', ...args),
  discardPortableSettings: (...args) => ipcRenderer.invoke('ssmt4:metadata:portable-settings', 'discard', ...args),
}
const quit = () => ipcRenderer.send('ssmt4:quit')
// 无原档案观测授权时不调用 IPC；应用仍可使用现有的本地存储路径。
if (observeBrowser) contextBridge.exposeInMainWorld('ssmt4BrowserStorage', {
  request: (action, payload) => ipcRenderer.invoke('ssmt4:browser-storage', action, payload),
  onClose: handler => {
    const listener = (_event, phase) => handler(phase)
    ipcRenderer.on('ssmt4:browser-storage:close', listener)
    return () => ipcRenderer.removeListener('ssmt4:browser-storage:close', listener)
  },
})

// 登录项属于桌面会话，浏览器页面只展示系统设置的可用状态。
contextBridge.exposeInMainWorld('ssmt4Desktop', {
  recovery, databaseReady, metadata,
  startupIssue: process.argv.includes('--ssmt4-startup-issue'),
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
    save: (id, json) => ipcRenderer.invoke('ssmt4:game-profile', 'save', id, json),
    preview: (id, json) => ipcRenderer.invoke('ssmt4:game-profile', 'preview', id, json),
    migotoCheck: (id, json) => ipcRenderer.invoke('ssmt4:game-profile', 'migoto-check', id, json),
    paths: (id, json) => ipcRenderer.invoke('ssmt4:game-profile', 'paths', id, json),
    launch: id => ipcRenderer.invoke('ssmt4:game-profile', 'launch', id),
    launchPublisher: (...args) => ipcRenderer.invoke('ssmt4:game-profile', 'launch-publisher', ...args),
    session: (...args) => ipcRenderer.invoke('ssmt4:game-profile', 'session', ...args),
    stop: (...args) => ipcRenderer.invoke('ssmt4:game-profile', 'stop', ...args),
    prefix: (action, id, path) => ipcRenderer.invoke('ssmt4:game-profile', action, id, path),
  },
  migoto: {
    read: (...args) => ipcRenderer.invoke('ssmt4:migoto', 'read', ...args),
    save: (...args) => ipcRenderer.invoke('ssmt4:migoto', 'save', ...args),
    local: source => ipcRenderer.invoke('ssmt4:migoto', 'local', { source }),
    releases: source => ipcRenderer.invoke('ssmt4:migoto', 'releases', { source }),
    deploy: (importer, taskId, mode, packages) => ipcRenderer.invoke('ssmt4:migoto', 'deploy', { importer, taskId, mode, packages }),
    undeploy: (importer, taskId, mode) => ipcRenderer.invoke('ssmt4:migoto', 'undeploy', { importer, taskId, mode }),
    mods: (game, task, operation) => ipcRenderer.invoke('ssmt4:migoto', 'mods', { game, task, operation }),
    openModFolder: (game, task, id) => ipcRenderer.invoke('ssmt4:migoto', 'mod-folder', id === undefined ? { game, task } : { game, task, id }),
    inspectModAssets: (game, task) => ipcRenderer.invoke('ssmt4:migoto', 'inspect-mod-assets', { game, task }),
    openModAssets: (game, task) => ipcRenderer.invoke('ssmt4:migoto', 'open-mod-assets', { game, task }),
  },
  remoteMods: {
    sources: game => ipcRenderer.invoke('ssmt4:migoto', 'remote-mods', { game, operation: { kind: 'sources' } }),
    catalog: (game, provider, query, page) => ipcRenderer.invoke('ssmt4:migoto', 'remote-mods', { game, operation: { kind: 'catalog', provider, query, page } }),
    description: (game, provider, item) => ipcRenderer.invoke('ssmt4:migoto', 'remote-mods', { game, operation: { kind: 'description', provider, item } }),
    details: (game, provider, item) => ipcRenderer.invoke('ssmt4:migoto', 'remote-mods', { game, operation: { kind: 'details', provider, item } }),
    nexusToken: (game, token) => ipcRenderer.invoke('ssmt4:migoto', 'remote-mods', { game, operation: token === null ? { kind: 'clear-nexus-token' } : { kind: 'save-nexus-token', token } }),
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
  onResourceProgress: callback => {
    // 页面只能取得进度数据；卸载时移除自己的订阅。
    const listener = (_event, progress) => callback(progress)
    ipcRenderer.on('ssmt4:resource-progress', listener)
    return () => ipcRenderer.removeListener('ssmt4:resource-progress', listener)
  },
  versionCheck: (...args) => ipcRenderer.invoke('ssmt4:version-check', ...args),
  // 下载限额只写全局配置，由下一次启动的宿主读取；不能用这个通道控制当前任务。
  downloadConfig: {
    read: () => ipcRenderer.invoke('ssmt4:download-config'),
    save: limits => ipcRenderer.invoke('ssmt4:download-config', limits),
  },
  // 缓存 API 仅暴露单项能力。保留实参数量，让主进程拒绝误传的本机路径或多余字段。
  cache: {
    scan: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cacheScan', ...args),
    status: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cacheStatus', ...args),
    summary: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cacheSummary', ...args),
    page: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cachePage', ...args),
    members: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cacheMembers', ...args),
    policy: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cachePolicy', ...args),
    savePolicy: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cacheSavePolicy', ...args),
    cleanSafe: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cacheCleanSafe', ...args),
    cleanStatus: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cacheCleanStatus', ...args),
    cleanPage: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cacheCleanPage', ...args),
    preview: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cachePreview', ...args),
    previewAdd: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cachePreviewAdd', ...args),
    cleanConfirm: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cacheCleanConfirm', ...args),
    autoStatus: (...args) => ipcRenderer.invoke('ssmt4:cache', 'cacheAutoStatus', ...args),
  },
  gameVerification: {
    start: (...args) => ipcRenderer.invoke('ssmt4:game-verification', 'verifyGame', ...args),
    status: (...args) => ipcRenderer.invoke('ssmt4:game-verification', 'gameVerificationStatus', ...args),
  },
  downloads: {
    enqueue: (kind, releaseId) => ipcRenderer.invoke('ssmt4:downloads', 'enqueue', kind, releaseId),
    enqueueMigoto: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'enqueueMigoto', ...args),
    enqueueRemoteMod: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'enqueueRemoteMod', ...args),
    // 不向页面暴露任意启动或解包接口。安装器只能按冻结任务号确认一次。
    gameStatus: gameId => ipcRenderer.invoke('ssmt4:downloads', 'gameStatus', gameId),
    enqueueGame: (gameId, channel, quality) => ipcRenderer.invoke('ssmt4:downloads', 'enqueueGame', gameId, channel, quality),
    // 保留实参数量，防止误传路径或选项后仍提交变更。
    bindGameDirectory: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'bindGameDirectory', ...args),
    forgetGameDirectory: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'forgetGameDirectory', ...args),
    checkGameDirectoryUpdate: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'checkGameDirectoryUpdate', ...args),
    applyGameDirectoryUpdate: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'applyGameDirectoryUpdate', ...args),
    gameDirectoryUpdateFiles: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'gameDirectoryUpdateFiles', ...args),
    repairPreview: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'repairPreview', ...args),
    repairApply: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'repairApply', ...args),
    repairCancel: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'repairCancel', ...args),
    repairFiles: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'repairFiles', ...args),
    enqueueLauncherInstaller: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'enqueueLauncherInstaller', ...args),
    previewRules: (gameId, jobId) => ipcRenderer.invoke('ssmt4:downloads', 'previewRules', gameId, jobId),
    applyRules: (gameId, jobId, revision) => ipcRenderer.invoke('ssmt4:downloads', 'applyRules', gameId, jobId, revision),
    restoreRules: (gameId, jobId) => ipcRenderer.invoke('ssmt4:downloads', 'restoreRules', gameId, jobId),
    verifyGame: (gameId, jobId) => ipcRenderer.invoke('ssmt4:downloads', 'verifyGame', gameId, jobId),
    uninstallGame: (gameId, jobId) => ipcRenderer.invoke('ssmt4:downloads', 'uninstallGame', gameId, jobId),
    installerDetails: id => ipcRenderer.invoke('ssmt4:downloads', 'installerDetails', id),
    confirmInstaller: (id, runtimeKey) => ipcRenderer.invoke('ssmt4:downloads', 'confirmInstaller', id, runtimeKey),
    list: (scope, cursor) => cursor === undefined ? ipcRenderer.invoke('ssmt4:downloads', 'list', scope)
      : ipcRenderer.invoke('ssmt4:downloads', 'list', scope, cursor),
    // 保留实参数量供主进程拒绝带筛选条件的清空，不能忽略多余参数后误删全表。
    clearHistory: (...args) => ipcRenderer.invoke('ssmt4:downloads', 'clearHistory', ...args),
    get: id => ipcRenderer.invoke('ssmt4:downloads', 'get', id),
    pause: id => ipcRenderer.invoke('ssmt4:downloads', 'pause', id),
    resume: id => ipcRenderer.invoke('ssmt4:downloads', 'resume', id),
    cancel: id => ipcRenderer.invoke('ssmt4:downloads', 'cancel', id),
  },
  // 导入目录由宿主选择；页面可传回已有登记的路径以移除记录，下载则只传版本标识。
  proton: {
    ...versions('proton'),
    importInstalled: () => ipcRenderer.invoke('ssmt4:proton', 'import'),
    forget: path => ipcRenderer.invoke('ssmt4:proton', 'forget', path),
  },
  dxvk: versions('dxvk'),
  vkd3d: versions('vkd3d'),
})
