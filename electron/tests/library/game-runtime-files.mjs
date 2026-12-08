import assert from 'node:assert/strict'
import { access, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'

export async function fixtureFile(path, content = '', mode = 0o600) {
  try {
    await mkdir(dirname(path), { recursive: true })
    await writeFile(path, content, { mode })
  } catch (cause) {
    // 区分夹具准备失败与实际的运行环境回归。
    throw new Error(`无法创建运行环境测试夹具：${path}`, { cause })
  }
  return path
}

export async function fixtureIo(operation, path, ...args) {
  try {
    return await operation(path, ...args)
  } catch (cause) {
    // 链接和重命名失败同时报告源路径和目标路径。
    const location = cause?.dest ? `${path} → ${cause.dest}` : path
    throw new Error(`运行环境测试文件操作 ${operation.name} 失败：${location}`, { cause })
  }
}

export async function fixtureWorkspace(t, prefix) {
  const root = await fixtureIo(mkdtemp, join(tmpdir(), prefix))
  // 创建后立即登记清理，后续准备夹具失败也不会留下目录。
  t.after(() => fixtureIo(rm, root, { recursive: true, force: true }))
  return root
}

export async function readFixtureJson(path) {
  const content = await fixtureIo(readFile, path, 'utf8')
  try {
    return JSON.parse(content)
  } catch (cause) {
    throw new Error(`无法解析运行环境测试 JSON：${path}`, { cause })
  }
}

export function assertMissing(path, probe = access) {
  // 默认不打开文件；指定操作时保留其原始错误码供断言检查。
  const accessible = probe(path)
  return assert.rejects(accessible, { code: 'ENOENT' }, path)
}
