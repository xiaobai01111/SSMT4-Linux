// 忽略各文件的中间摘要；Node 在最终累计摘要前发送整套测试的覆盖率。
export default async function* results(events) {
  let coverage
  for await (const { type, data } of events) {
    if (type === 'test:coverage') coverage = data.summary
    if (type === 'test:summary' && data.file === undefined) yield JSON.stringify({ ...data.counts, coverage }) + '\n'
  }
}
