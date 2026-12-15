import { gameProfileDefaults as bundled } from '../../shared/runtimeDeclarations.ts'
import { runtimeResource } from '../../shared/runtimeResource.ts'

const template = runtimeResource('gameProfileDefaults', bundled)
export interface GameInfo {
  configName: string
  displayName: string
  icon: string
  cover: string
  backgroundType: 'image' | 'video'
  image: string
  video: string
  fit: 'cover' | 'contain' | 'fill'
  loop: boolean
  muted: boolean
}

export interface GameBackground {
  url: string
  type: GameInfo['backgroundType']
  fit: GameInfo['fit']
  loop: boolean
  muted: boolean
}

// 名称初始值来自资源库；编辑配置名称不会改变用于存储配置的游戏 ID。
export function infoDefaults(id: string, name: string): GameInfo {
  return { ...template.info, configName: id, displayName: name } as GameInfo
}

function localPath(path: string) {
  if (path.startsWith('//')) return undefined
  if (path.startsWith('/')) return path
  if (!/^file:\/\//i.test(path)) return undefined
  const url = new URL(path)
  return url.protocol === 'file:' && !url.host ? decodeURIComponent(url.pathname) : undefined
}

function localMediaUrl(path: string) {
  // 桌面开发和静态窗口都经媒体协议由 Rust 读取文件。网页预览没有本地媒体协议。
  if (typeof window === 'undefined' || !window.ssmt4Desktop) return undefined
  const file = localPath(path)
  // 将整个文件名放入查询参数，避免 #、?、% 或空格被当作 URL 语法。
  return file && 'ssmt4-game-media://local/?path=' + encodeURIComponent(file)
}

// 只返回可交给媒体元素的地址；不读取文件内容，也不放行任意协议。
export function mediaSource(path?: string): string | undefined {
  if (!path) return undefined
  if (/^data:(?:image\/(?:png|jpeg|gif|webp|avif|x-icon|svg\+xml)|video\/(?:mp4|webm|ogg));base64,/i.test(path)) return path
  try {
    if (/^https?:\/\//i.test(path)) return new URL(path).href
    return localMediaUrl(path)
  } catch {
    // 用户正在输入不完整的 URL 时保持表单可编辑，预览区解释失败原因。
    return undefined
  }
}

export function gameBackground(info?: GameInfo): GameBackground | undefined {
  if (!info) return undefined
  // 读取当前背景类型的路径。切换类型时仍可保留另一种媒体的配置。
  const url = mediaSource(info[info.backgroundType])
  if (!url) return undefined
  return { url, type: info.backgroundType, fit: info.fit, loop: info.loop, muted: info.muted }
}

export function gameCoverSources(info?: GameInfo) {
  // 静态封面按横幅、背景图片、登记资源的顺序回退。视频仅在首页和预览区播放。
  return [mediaSource(info?.cover), info?.backgroundType === 'image' ? mediaSource(info.image) : undefined]
}
