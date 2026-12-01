const languages = { 'zh-CN': 'zh_CN.UTF-8', 'zh-TW': 'zh_TW.UTF-8', en: 'en_US.UTF-8', ja: 'ja_JP.UTF-8' }
const vkd3dDebug = new Set(['off', 'warn', 'err', 'fixme', 'trace'])
const featureLevels = new Set(['12_0', '12_1', '12_2'])
const syncIntervals = new Map([['on', 1], ['off', 0]])
// 保留宿主自身的路径变量，防止子进程把桌面套接字或继承来的 UMU 请求当作本次启动。
const launcherEnv = /^(?:SSMT4_|ELECTRON_|STEAM_COMPAT_|UMU_)/
const reserved = new Set(['WINEPREFIX', 'PROTONPATH', 'PROTON_VERB', 'GAMEID', 'STORE', 'EXE'])

export class LaunchError extends Error {}

export function steamId(input) {
  const id = input.trim()
  if (id && (!/^[1-9][0-9]{0,9}$/.test(id) || Number(id) > 0xffffffff)) {
    throw new LaunchError('Steam App ID 必须是有效的正整数。')
  }
  return id
}

function allowed(key) { return !launcherEnv.test(key) && !reserved.has(key) }

// 兼容层把布尔开关作为字符串环境变量读取。
function flag(enabled) { return enabled ? '1' : '0' }

export function validateGameVariable(key, value) {
  // 空表格行不会交付给子进程；宿主保留键即使值为空也不能覆盖。
  if (key && (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(key) || !allowed(key) || typeof value !== 'string' || value.includes('\0'))) {
    throw new LaunchError('自定义环境变量包含无效或保留的名称，或包含无效的值。')
  }
}

function setGameVariables(env, rows) {
  for (const { key, value } of rows) {
    // 同名变量按界面从上到下覆盖。
    if (!key) continue
    validateGameVariable(key, value)
    Object.defineProperty(env, key, { value, enumerable: true, configurable: true, writable: true })
  }
}

function protonEnvironment(env, proton, inherited) {
  const locale = Object.hasOwn(languages, proton.language) ? languages[proton.language] : ''
  if (locale) Object.assign(env, { LANG: locale, LC_ALL: locale, HOST_LC_ALL: locale })
  // 新版 Wine 可能忽略 Esync；保留旧版 Proton 使用的开关及默认值。
  Object.assign(env, {
    PROTON_LOG: flag(proton.log === true),
    PROTON_NO_ESYNC: flag(proton.esync === false),
    PROTON_NO_FSYNC: flag(proton.fsync === false),
  })
  if (proton.disableD3d12) {
    // Proton 会在 Wine 覆盖表尾重设 d3d12=n；VKD3D 缺少必要的 Vulkan 功能时仍会拒绝创建设备。
    // shortcut: 依赖 VKD3D-Proton 的扩展检查；其他 D3D12 实现需另行提供禁用方式。
    env.VKD3D_DISABLE_EXTENSIONS = [inherited.VKD3D_DISABLE_EXTENSIONS, 'VK_EXT_robustness2,VK_KHR_robustness2'].filter(Boolean).join(',')
  }
  applyText(env, { WINEDEBUG: proton.wineDebug, WINEDLLOVERRIDES: proton.dllOverrides })
  if (proton.disableSteamOverlay) disableOverlay(env, inherited)
  const disabledDlls = [
    proton.disableD3d12 && 'd3d12,d3d12core=',
    proton.gstreamer === false && 'winegstreamer=',
  ].filter(Boolean)
  if (disabledDlls.length) env.WINEDLLOVERRIDES = [env.WINEDLLOVERRIDES ?? inherited.WINEDLLOVERRIDES, ...disabledDlls].filter(Boolean).join(';')
}

function applyText(env, values) {
  // 留空的文本框交给系统、组件配置文件或 Proton 默认值处理。
  for (const [key, value] of Object.entries(values)) {
    if (value) env[key] = value
  }
}

function disableOverlay(env, inherited) {
  env.SteamNoOverlayUIDrawing = '1'
  // Steam 启动本应用时可能已经预加载 Overlay，仅移除该库并停用 Windows 渲染入口。
  env.LD_PRELOAD = (inherited.LD_PRELOAD ?? '').split(/[:\s]+/u)
    .filter(path => path && !/(?:^|\/)gameoverlayrenderer\.so$/.test(path)).join(':')
  env.WINEDLLOVERRIDES = [env.WINEDLLOVERRIDES ?? inherited.WINEDLLOVERRIDES, 'gameoverlayrenderer,gameoverlayrenderer64='].filter(Boolean).join(';')
}

function dxvkOptions(dxvk) {
  const options = []
  if (dxvk.maxFps > 0) {
    // 同时支持旧版 DXGI/D3D9 配置键和新版统一的帧率限制键。
    options.push(...['dxvk', 'dxgi', 'd3d9'].map(api => `${api}.maxFrameRate=${Math.max(1, Math.round(dxvk.maxFps))}`))
  }
  const interval = syncIntervals.get(dxvk.vsync)
  if (interval !== undefined) {
    options.push(`dxgi.syncInterval=${interval}`, `d3d9.presentInterval=${interval}`)
  }
  if (dxvk.dlss === true) options.push('dxvk.enableNvCudaInterop=True')
  if (dxvk.gplAsyncCache === true) options.push('dxvk.gplAsyncCache=True')
  // 仅清空环境变量仍会回退到配置文件中的名称过滤。
  if (dxvk.disableGpuFilter) options.push('dxvk.deviceFilter=""')
  return options
}

function dxvkEnvironment({ env, inherited }, dxvk, configFile) {
  applyText(env, { DXVK_CONFIG_FILE: configFile, DXVK_HUD: dxvk.hud })
  if (dxvk.disableGpuFilter) Object.assign(env, { DXVK_FILTER_DEVICE_NAME: '', DXVK_FILTER_DEVICE_UUID: '' })
  else if (dxvk.gpuFilter) env.DXVK_FILTER_DEVICE_NAME = dxvk.gpuFilter
  const options = dxvkOptions(dxvk)
  // DXVK 在文件之后解析内联选项，应用界面中明确选择的帧率和垂直同步。
  if (options.length) env.DXVK_CONFIG = [inherited.DXVK_CONFIG, ...options].filter(Boolean).join(';')
  // NVAPI 为游戏提供 DLSS 所需的接口，游戏和驱动仍决定是否提供相应功能。
  const nvapi = dxvk.nvapi === true || dxvk.dlss === true
  Object.assign(env, {
    PROTON_ENABLE_NVAPI: flag(nvapi), PROTON_DISABLE_NVAPI: flag(!nvapi),
    DXVK_ASYNC: flag(dxvk.async === true), DXVK_HDR: flag(dxvk.hdr === true),
    DXVK_SHADER_CACHE: flag(dxvk.shaderCache !== false),
    DXVK_STATE_CACHE: flag(dxvk.stateCache !== false),
  })
}

function vkd3dFlags(vkd3d, inherited) {
  const config = (vkd3d.config || inherited.VKD3D_CONFIG || '').split(/[,;\s]+/u).filter(Boolean)
  // 明确选择 DXR 时移除手写配置中的互斥标记，其余按原顺序传入。
  if (vkd3d.dxr === 'on' || vkd3d.dxr === 'off') {
    const compatible = config.filter(flag => !['dxr', 'dxr11', 'nodxr'].includes(flag))
    return [...compatible, vkd3d.dxr === 'on' ? 'dxr' : 'nodxr']
  }
  return config
}

function vkd3dEnvironment(env, vkd3d, inherited) {
  const flags = vkd3dFlags(vkd3d, inherited)
  if (flags.length) env.VKD3D_CONFIG = flags.join(',')
  if (vkd3d.debug === 'off') {
    if (inherited.VKD3D_DEBUG === undefined) env.VKD3D_DEBUG = 'none'
  } else if (vkd3dDebug.has(vkd3d.debug)) env.VKD3D_DEBUG = vkd3d.debug
  if (featureLevels.has(vkd3d.featureLevel)) env.VKD3D_FEATURE_LEVEL = vkd3d.featureLevel
  if (vkd3d.shaderCache === false) env.VKD3D_SHADER_CACHE_PATH = '0'
}

function compatibilityEnvironment(context, runtime, files) {
  const { env, inherited } = context
  protonEnvironment(env, runtime.proton, inherited)
  const wineD3d = runtime.dxvk.version === 'disabled'
  env.PROTON_USE_WINED3D = wineD3d ? '1' : '0'
  if (wineD3d) return
  dxvkEnvironment(context, runtime.dxvk, files.dxvkConfig)
  if (!runtime.proton.disableD3d12 && runtime.vkd3d.version !== 'disabled') vkd3dEnvironment(env, runtime.vkd3d, inherited)
}

export function launchEnvironment({ config, target }, files, inherited = process.env) {
  // 环境仅交给游戏子进程，桌面进程及后续其他游戏读取的环境不会被改写。
  const env = Object.fromEntries(Object.entries(inherited).filter(([key]) => allowed(key)))
  // 仅已应用的安装回执提供这两个默认值，不改变宿主或其他游戏的环境。
  const written = target?.steamDeck === true ? { STEAMDECK: '1', SteamOS: '1' } : {}
  const { runtime, launch } = config
  const appId = steamId(runtime.steamAppId)
  if (appId) Object.assign(written, { SteamAppId: appId, SteamGameId: appId })
  if (runtime.mode === 'proton') {
    compatibilityEnvironment({ env: written, inherited: env }, runtime, files)
    if (env.PROTON_LOG_DIR === undefined) written.PROTON_LOG_DIR = files.prefix
    // UMU 从 GAMEID 推导 Steam ID。路径和执行动词必须沿用本次已核对的游戏与前缀。
    Object.assign(written, {
      WINEPREFIX: files.prefix, PROTONPATH: files.proton, PROTON_VERB: 'waitforexitandrun',
      GAMEID: appId ? 'umu-' + appId : 'umu-default',
    })
    if (runtime.proton.pressureVessel === false) {
      // UMU 默认代填这些兼容数据；直启保留同一前缀及 Proton 日志文件名。
      Object.assign(written, {
        STEAM_COMPAT_DATA_PATH: files.prefix, STEAM_COMPAT_CLIENT_INSTALL_PATH: '',
        STEAM_COMPAT_INSTALL_PATH: files.cwd, UMU_ID: written.GAMEID,
        SteamAppId: appId || 'default', SteamGameId: appId || 'default',
      })
    }
  }
  // 保留写入来源，不将宿主继承的 none 误认为启动器默认。
  const envProvenance = { keys: Object.keys(written), defaultVkd3dDebug: written.VKD3D_DEBUG === 'none' }
  // 自定义变量最后覆盖；固定兼容层身份的键不能写在游戏环境表中。
  Object.assign(env, written)
  setGameVariables(env, launch.env)
  return { env, envProvenance }
}
