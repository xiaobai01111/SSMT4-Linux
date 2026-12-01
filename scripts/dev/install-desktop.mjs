import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { installDesktopLauncher } from '../../electron/desktop/autostart.mjs'

// 启动项记录此项目的绝对路径，与调用脚本时的工作目录无关。
const root = resolve(fileURLToPath(new URL('../..', import.meta.url)))
const file = await installDesktopLauncher(root)
console.log(`已安装桌面启动器：${file}`)
