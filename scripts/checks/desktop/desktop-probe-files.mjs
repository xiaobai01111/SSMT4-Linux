import assert from 'node:assert/strict'
import { access, readFile, stat } from 'node:fs/promises'
import { join } from 'node:path'

// 真实桌面检查只使用已打包的页面，缺少产物时不能改走开发站点。
export async function requirePackagedPage(root) {
  const index = join(root, '.output/public/index.html')
  try {
    await access(index)
  } catch (cause) {
    throw new Error(`桌面探针需要已经生成的静态页面：${index}`, { cause })
  }
}

// 文本断言保留原始换行；失败时标明是活动文件、备份还是保全副本。
export async function assertTextFile(path, expected) {
  const actual = await readFile(path, 'utf8')
  assert.equal(actual, expected, path)
}

// 用于用户实际看到的 UTF-8 预览和必须逐字节保留的二进制原件。
export async function assertFileBytes(path, expected, message = path) {
  const actual = await readFile(path)
  assert.deepEqual(actual, expected, message)
}

// 校验发布文件的权限，不用父目录权限代替文件本身的隐私约束。
export async function assertPrivateFile(path) {
  const { mode } = await stat(path)
  assert.equal(mode & 0o777, 0o600, path)
}
