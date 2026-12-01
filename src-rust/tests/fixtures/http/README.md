# 下载测试服务

使用 Python 3 和 OpenSSL，在测试进程拥有的空目录启动服务。

```sh
python3 -B src-rust/tests/fixtures/http/download_server.py /tmp/独占测试目录
```

等待服务原子写入 `ports`。三行分别是 HTTP、证书匹配的 HTTPS 和证书名称不匹配的 HTTPS 端口。三个端口都绑定在 `127.0.0.1`。HTTPS 客户端可单独信任同目录的 `ca.pem`。每次运行生成新的测试 CA 和叶证书。测试结束由父进程终止服务并回收目录。

默认资源是 `/file`。A 长 65,537 字节，第 i 个字节为 `(i × 31 + 7) % 251`。B 只在第 2 块的第一个字节作异或 255，默认块长为 4,096 字节。下面的摘要可供客户端断言，服务端不会把摘要作为响应头发送。

| 资源 | 默认 SHA-256 |
| --- | --- |
| A | 186ecbca9e96dd4161bddd2a1b83578f69841c33036c83244c72e9d7ee1fd058 |
| B | 10a491efce58dd4745fe92389265754665c04511ebb650e032d6c595c4332508 |

通过同目录的 `scenario.json` 给路径配置有序响应规则。一个请求选取第一个匹配的未使用规则，规则设置 `repeat: true` 时不消耗其匹配次数。配置过的路径在规则耗尽后返回默认 A。用原子替换更新规则时，已消耗的规则索引保留。

```json
{
  "/file": [
    {"match": {"Range": "bytes=4096-8191"}, "short": 171},
    {"match": {"Range": "bytes=8192-12287"}, "gate_body": [24, "piece-2"]},
    {"match": {"If-Range": "\"fixture-A\""}, "variant": "B", "repeat": true}
  ],
  "/retry": [
    {"status": 503, "headers": [["Retry-After", "1"]]},
    {"repeat": true}
  ]
}
```

- `size`、`variant`、`block_size` 控制实体。默认强 ETag 分别为 `"fixture-A"` 和 `"fixture-B"`。`etag` 可设为其他字符串、弱 ETag 或 null。`range: false` 让服务忽略 Range，默认实现强标签的 If-Range 与越界 416。
- `status` 发指定状态和空实体。由 `headers` 覆盖同名头，可用重复的键值对制造冲突，或用 null 移除一个头。`framing` 可为 `length`、`close`、`chunked` 或 `broken-chunked`。`short` 在不改头的前提下截短实体。`disconnect` 在发送头前断开。`raw_headers` 可完全替换响应头并在发送后关闭连接。
- `delay_headers_ms` 和 `delay_body_ms` 控制客户端超时用例。`gate_headers` 在发头前暂停，`gate_body` 在恰好写到指定实体字节数时暂停，`gate_eof` 在 chunked 终止帧或关闭边界前暂停。每个屏障由服务创建 `<名称>.reached`，测试创建 `<名称>.release` 放行，超时为 15 秒。固定 Content-Length 已收齐的客户端可以在服务端到达关闭边界前完成。
- `requests.jsonl` 逐行记录请求编号、连接编号、源地址、方法、Range、If-Range、选中的状态与单调时间。结束记录具有相同请求编号。故意发送原始头或提前断开时，所选状态也会记录在请求里。

## 下载中心与桌面验收

先启动上面的服务并等 `ports` 出现。然后在仓库根目录运行：

```sh
python3 -B src-rust/tests/fixtures download.seed target/debug/ssmt4-linux "$h" "$http"
```

从其他工作目录运行时可使用夹具目录的绝对路径；二进制及数据目录仍相对于调用者的工作目录解析。

`$h` 必须是空的临时 HOME；`$http` 是上述进程独占的服务目录。脚本为三类组件准备活动来源和缓存；无后缀 URL 通过 `"archive": "proton.tar.gz"` 等规则绑定本目录的归档，支持 Range、ETag 和请求日志。默认 Proton 为含可执行入口的 gzip tar；DXVK 为带 `x64/dxgi.dll` 的 ZIP（SHA-512）；VKD3D 为带 `x86/d3d12.dll` 和 `x64/d3d12core.dll` 的 zstd tar。测试 DLL 具有 PE/COFF 头，不是改名的文本。

在仓库根用 `HOME="$h" XDG_DATA_HOME="$h/.local/share" XDG_CONFIG_HOME="$h/.config" XDG_CACHE_HOME="$h/.cache" PATH="$h/bin:$PATH" target/debug/ssmt4-linux desktop` 启动原生宿主和 Electron。不要单独启动渲染端或手动刷新远端清单。三个设置页保留 `<kind>.first`、`.queued`、`.cancel`、`.paused`、`.ready`、`.bad`、`.wrong-digest`。前四项在第二块 `.reached` 时可用 `touch "$http/<kind>.<name>.release"` 放行；`.ready` 不设屏障。`.bad` 是摘要正确的非归档；`.wrong-digest` 是摘要错误的真实归档。

可先下单两个 Proton，暂停首项观察第二项开始，再继续首项验证它不抢占。取消第二项后，`touch "$h/hold-extract" "$http/proton.first.release"`；在解包的条目数更新后检查控制状态、切换页面或截图。`rm "$h/hold-extract"` 让真实 `bsdtar` 包装器返回退出状态并完成发布。`$h/extract.log` 每行是一棵实际解包工作树；不要把该 HOME、测试包装器或 HTTP 服务用于个人库。验收完成时终止 Python 服务并清理临时目录。

验收安装请以管理页显示的真实路径为准，例如 `DXVK/Fixture/dxvk.ready/x64/dxgi.dll`。解包屏障停住时，`$h/.SSMT4-Linux/cache/<十进制 jobId>/archive` 是下载正文，同目录的 `job.json` 与 `transfer.json` 分别记录安装和传输阶段；`<组件大写名称>/unpack-*` 是暂存树，不是最终安装。解除屏障后核对最终目录与收据，成功或取消任务的自有缓存应被清理。卸载后本地选项消失，下载中心的完成历史仍在。

额外样本覆盖平铺 xz Proton、DXVK tar.gz、Sarek 的 `build/<架构>/`、D7VK 与 RTX Remix 的 ZIP，以及 WineHQ 仅源码发行版。源码可列出但不能安装。

自动崩溃场景使用同一个回环服务和独立临时 HOME。文件改名、删除的精确切点使用 Linux seccomp 用户通知与系统 `libseccomp.so.2`：测试父进程拦住指定文件系统调用，核对实际目录与收据，再向自己的子进程发 `SIGKILL`。安装历史提交和卸载登记删除则由测试宿主在业务事务里同步通知。缺少所需测试能力会报错，不会跳过。正常宿主、桌面和手工验收不需要这些切点或 libseccomp。
