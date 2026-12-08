import { rename } from 'node:fs/promises'
import { DatabaseSync } from 'node:sqlite'

export const trusted = (report, kind, key) => report.items.find(item =>
  item.kind === kind && item.key === key && item.source === 'trusted')

export function databaseReader(path, { bigInts = true } = {}) {
  return (sql, ...params) => {
    // 每次读回使用独立的只读连接，不让验证器占住业务事务的锁。
    using db = new DatabaseSync(path, { readOnly: true, timeout: 2_000 })
    const statement = db.prepare(sql)
    // 游戏安装号可能超过安全整数；普通窗口旧夹具的回读保持默认数值类型。
    statement.setReadBigInts(bigInts)
    return statement.all(...params)
  }
}

export async function parkProfile(profile, parked) {
  // 改名而非复制，放回后仍是同一个 Chromium 档案及目录身份。
  await rename(profile, parked).catch(cause => { throw new Error(`无法暂移 Chromium 档案：${profile}`, { cause }) })
  // 断言失败也放回原档案；若放回也失败，异步析构会保留两个错误。
  const restoreProfile = async () => {
    await rename(parked, profile).catch(cause => { throw new Error(`无法放回 Chromium 原档案：${parked}`, { cause }) })
  }
  return { [Symbol.asyncDispose]: restoreProfile }
}
