import { writeFileSync } from 'node:fs'
import { setTimeout as delay } from 'node:timers/promises'

// 复现 CLI 在 stdout 打印进度和错误，在 stderr 打印独立警告的输出方式。
process.stdout.write('● Nuxt 4.6.4\n  ➜ Local: http://127.0.0.1:3000/\n✔ Vite client built in 25ms\n[info] watching synthetic source files\n◆ First render in 639ms\n')
process.stderr.write('\x1b[33m[warn]\x1b[0m deprecated option\n')
process.stderr.write('[fatal] compiler unavailable\n')
process.stdout.write('■ Failed to compile /home/test-user/dev project/src/App.vue\n  at compile (/home/test-user/dev project/src/App.vue:9:4)\n')
process.stdout.write('[error] HTTP request rejected\n  Authorization: Bearer synthetic-http-bearer\n  Upstream detail:\tconnection reset\n')
if (process.env.SSMT4_TEST_PROCESS_OUTPUT === 'auth') {
  // 覆盖 consola 的两种输出。授权码延后到达，跨过宿主合并多行日志的等待时间。
  for (const [left, right, token] of [[' > ', '', 'FakeConsoleA1234'], [' │  ', '  │', 'FakeConsoleU5678']]) {
    // 授权盒紧随上一条故障，浏览器描述不能误归到该故障的续行。
    process.stdout.write(left + 'A browser is requesting permissions of writing files and running commands from the DevTools UI.' + right + '\n')
    process.stdout.write(left + 'private-browser-description' + right + '\n')
    process.stdout.write(left + 'http://127.0.0.1:3000/__nuxt_devtools__/auth?token=' + token + right + '\n')
    process.stdout.write(left + 'Or manually copy and paste the following token:' + right + '\n')
    process.stdout.write(left + right + '\n')
    await delay(120)
    process.stdout.write(left + token.slice(0, 4))
    process.stdout.write(token.slice(4) + right + '\n')
  }
  process.stdout.write('[error] after permission requests\n')
}
if (process.env.SSMT4_TEST_PROCESS_OUTPUT === 'crash') {
  // 管道中的超长行和进程退出前无换行的诊断均走实际读端。
  process.stderr.write('[error] ' + 's'.repeat(75000) + 'private-tail\nSyntaxError: invalid route')
  process.exitCode = 23
} else {
  writeFileSync(process.env.SSMT4_DEV_READY, '41236')
  const running = setInterval(() => {}, 1000)
  process.on('SIGTERM', () => {
    clearInterval(running)
    process.stderr.write('Error: compiler shutdown diagnostic')
  })
}
