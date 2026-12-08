import { constants } from 'node:fs'
import { link, lstat, mkdtemp, open, readlink, rename, rm, unlink, writeFile } from 'node:fs/promises'
import { LaunchError } from './environment.mjs'

const directoryFlags = constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW
// 打开 INI 时不经符号链接，遇到 FIFO 也不等待写入方。
const fileFlags = constants.O_RDONLY | constants.O_NONBLOCK | constants.O_NOFOLLOW
const uid = BigInt(process.getuid())
const sameFile = (a, b) => a.dev === b.dev && a.ino === b.ino

export const iniPathConflict = (path, cause) => new LaunchError(`3DMigoto INI 路径冲突：${path}。只能处理任务内自己拥有的普通文件和目录，不能使用链接。`, { cause })

export async function openIniDirectory(display, path = display, optional = false) {
  const handle = await open(path, directoryFlags).catch(cause => {
    if (optional && cause.code === 'ENOENT') return null
    throw iniPathConflict(display, cause)
  })
  if (!handle) return null
  try {
    // /proc 给出已打开目录的物理位置，而不是原路径的拼写。
    const location = `/proc/self/fd/${handle.fd}`
    if ((await handle.stat({ bigint: true })).uid !== uid || await readlink(location) !== display) throw iniPathConflict(display)
    return { display, path: location, [Symbol.asyncDispose]: () => handle[Symbol.asyncDispose]() }
  } catch (error) {
    await handle.close()
    throw error
  }
}

export function openIniChild(folder, name, optional = false) {
  // 后续打开子项直接从目录描述符出发，不重新穿过原路径。
  return openIniDirectory(`${folder.display}/${name}`, `${folder.path}/${name}`, optional)
}

export async function withOwnedIni(folder, name, use) {
  // 持有核对过的 inode 直至编辑结束；硬链接可能是目录外文件的别名。
  const path = `${folder.path}/${name}`
  const display = `${folder.display}/${name}`
  await using handle = await open(path, fileFlags).catch(cause => { throw iniPathConflict(display, cause) })
  const info = await handle.stat({ bigint: true })
  if (!info.isFile() || info.uid !== uid || info.nlink !== 1n) throw iniPathConflict(display)
  return await use({ folder, name, path, display, handle, info })
}

async function unchanged({ path, display, info }) {
  // 发布前拒绝路径替换、就地修改和新增硬链接。
  const current = await lstat(path, { bigint: true }).catch(cause => { throw iniPathConflict(display, cause) })
  if (!sameFile(current, info) || current.ctimeNs !== info.ctimeNs || current.nlink !== 1n) throw iniPathConflict(display)
}

export async function replaceIni(file, content) {
  // 写入完成后再发布，避免磁盘空间不足时截断已有 INI。
  const stage = await mkdtemp(`${file.folder.path}/.ini-`)
  const next = `${stage}/new`
  try {
    await writeFile(next, content, { flag: 'wx', mode: Number(file.info.mode & 0o777n) })
    await unchanged(file)
    await rename(next, file.path)
  } finally {
    await rm(stage, { recursive: true, force: true })
  }
}

export async function disableRogue(file, entries) {
  const { folder, name, path, display, info } = file
  const target = `DISABLED_${name}`
  const message = `3DMigoto INI 禁用路径冲突：${display} → ${target}，不会覆盖已有文件。`
  // Wine 以不区分大小写的方式查找，已存在的禁用副本或重名来源都不可覆盖。
  const names = [name.toLowerCase(), target.toLowerCase()]
  if (entries.some(entry => entry.name !== name && names.includes(entry.name.toLowerCase()))) throw new LaunchError(message)
  const destination = `${folder.path}/${target}`
  await unchanged(file)
  // link 原子地保留目标名（不覆盖）；随后只移除经确认的旧名称。
  await link(path, destination).catch(cause => { throw new LaunchError(message, { cause }) })
  if (!sameFile(await lstat(path, { bigint: true }), info) || !sameFile(await lstat(destination, { bigint: true }), info)) throw iniPathConflict(display)
  await unlink(path)
}
