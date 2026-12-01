// 所有本地控制台说明都取自这里；操作名不能来自网址、配置内容或用户输入。
const descriptions = {
  profile_read: '读取游戏配置失败', profile_save: '保存游戏配置失败',
  profile_import: '导入游戏配置失败', profile_copy: '复制游戏配置失败',
  game_launch: '启动游戏失败', game_preview: '预览启动命令失败', game_status: '读取游戏安装状态失败',
  game_session: '读取游戏运行状态失败', game_stop: '终止游戏失败',
  game_maintenance: '游戏安装操作失败', game_prefix: '游戏前缀操作失败', game_path: '选择游戏路径失败',
  game_directory_update: '更新外部游戏目录失败',
  game_artwork: '读取游戏图像失败', game_logs: '读取游戏日志失败', home_read: '读取启动栏失败', home_save: '保存启动栏失败',
  migoto_read: '读取 3DMigoto 设置失败', migoto_save: '保存 3DMigoto 设置失败',
  downloads_list: '读取下载任务失败', downloads_clear: '清空下载历史失败', downloads_change: '更改下载任务失败',
  downloads_installer: '读取安装器详情失败', downloads_config_read: '读取下载配置失败', downloads_config_save: '保存下载配置失败',
  runtime_list: '读取运行库列表失败', runtime_change: '更改运行库失败',
  preferences_read: '读取界面偏好失败', preferences_save: '保存界面偏好失败', storage_change: '存储操作失败',
  onboarding_read: '读取初始化状态失败', onboarding_complete: '保存初始化完成状态失败',
  bookmarks_read: '读取收藏失败', bookmarks_save: '保存收藏失败', browser_open: '打开网页失败',
  system_probe: '读取系统探测结果失败', system_autostart: '读写登录项失败',
  resources_check: '检查应用资源失败', version_check: '检查应用版本失败',
  cache_scan: '扫描应用缓存失败', cache_page: '读取缓存分页失败',
  cache_policy_read: '读取缓存清理策略失败', cache_policy_save: '保存缓存清理策略失败',
  cache_cleanup: '启动缓存清理失败', cache_cleanup_status: '读取缓存清理进度失败',
  cache_cleanup_page: '读取逐项清理结果失败',
  cache_preview: '生成缓存清理预览失败',
  cache_auto_status: '读取后台缓存状态失败',
  cache_auto_progress: '读取后台清理进度失败',
  github_token: '读写 GitHub 令牌失败',
  // 日志通道自身故障时也使用固定说明，不把异常回执写进本地控制台。
  logs_open: '打开日志窗口失败', logs_storage_read: '读取日志存储设置失败', logs_storage_save: '保存日志存储设置失败',
} as const

export type DiagnosticAction = keyof typeof descriptions

// 同一操作在宿主文件和无桌面桥的开发控制台使用一致的事件和错误码。
export function diagnosticEvent(event: DiagnosticAction) {
  return { module: 'ui', event, code: 'UI_' + event.toUpperCase(), message: descriptions[event] }
}

// 外部插件可使用自己的事件；只有这些预定义说明可直接写入无宿主的控制台。
export function knownDiagnostic(module: string, event: string) {
  if (module === 'ui' && Object.hasOwn(descriptions, event)) return diagnosticEvent(event as DiagnosticAction)
}
