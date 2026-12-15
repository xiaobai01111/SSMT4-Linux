# SSMT4-Linux

## 关于

SSMT4-Linux 是面向 Linux 的游戏启动器，可下载和校验游戏、导入已有游戏目录，并按游戏管理启动配置、Proton、DXVK、VKD3D 和 Mod。游戏与下载渠道由独立的 [SSMT4-Linux 资源仓库](https://github.com/xiaobai01111/SSMT4-Linux-resource) 维护。

### 支持的游戏

- 鸣潮（Wuthering Waves）
- 原神（Genshin Impact）
- 崩坏：星穹铁道（Honkai: Star Rail）
- 明日方舟：终末地（Arknights: Endfield）
- 绝区零（Zenless Zone Zero）
- 崩坏3（Honkai Impact 3rd）
- 异环（Neverness to Everness）

可用渠道、资源版本和安装方式以启动器当前读取到的游戏资源清单为准。

### 屏幕截图

<details>
<summary>鸣潮主页</summary>

![鸣潮主页](access/Wuthering%20Waves.png)

</details>

<details>
<summary>原神主页</summary>

![原神主页](access/Genshin%20Impact.png)

</details>

<details>
<summary>崩坏：星穹铁道主页</summary>

![崩坏：星穹铁道主页](access/Honkai%20Star%20Rail.png)

</details>

<details>
<summary>明日方舟：终末地主页</summary>

![明日方舟：终末地主页](access/Arknights%20Endfield.png)

</details>

<details>
<summary>下载中心</summary>

![下载中心](access/下载中心.png)

</details>

<details>
<summary>Mod 管理</summary>

![Mod 管理](access/Mod管理.png)

</details>

<details>
<summary>外观设置</summary>

![外观设置](access/设置.png)

</details>

## 交流群

- Discord：[https://discord.gg/MDkKPeAAa](https://discord.gg/MDkKPeAAa)
- QQ：1137479884

## 安装

从 [GitHub Releases](https://github.com/xiaobai01111/SSMT4-Linux/releases) 下载 `SSMT4-Linux-v<版本>-linux-x86_64.tar.gz`，解压后进入解压出的目录运行：

```bash
./SSMT4-Linux
```

发行压缩包需要 `PATH` 中的系统 Electron（已测试 44 系列），无需 Rust、pnpm 或重新生成前端。

查看支持的命令和参数：解压目录内运行 `./SSMT4-Linux --help`；安装 DEB、RPM 或 Arch 包后在终端运行 `SSMT4-Linux --help`。帮助不需要图形会话。

如果使用的是独立安装包，则无需系统 Electron。将下表中的文件名换成实际包名：

| 格式 | 安装或运行 |
| --- | --- |
| DEB | `sudo dpkg -i 文件.deb` |
| RPM | `sudo rpm -Uvh 文件.rpm` |
| Arch | `sudo pacman -U 文件.pkg.tar.zst` |
| AppImage | `chmod +x 文件.AppImage` 后运行 `./文件.AppImage` |
| Flatpak | `flatpak install --user --no-deps --no-related --bundle 文件.flatpak` |
| Snap | `sudo snap install --classic --dangerous 文件.snap`（本地包未签名） |

AppImage 需要 glibc 2.36+ 和可用的 Chromium 沙箱。Flatpak 需要 Freedesktop Platform 25.08 及匹配的图形扩展，不支持系统游戏会话。Snap 需要支持 classic 模式的 snapd 和已安装的 `core24`。

启动游戏还需要可用的显卡驱动、`systemd --user` 和 cgroup v2；Windows 游戏默认通过 `umu-run` 与 Proton 运行。

## 开发者与编译

前端使用 Nuxt 4、Vue 3 和 TypeScript 6，依赖版本由 [`pnpm-lock.yaml`](pnpm-lock.yaml) 锁定。

### 先决条件

本地开发需要 Git 和 Linux x86_64 环境；运行开发桌面还需要图形会话。

| 用途 | 工具链 | 版本或要求 |
| --- | --- | --- |
| 前端构建 | Node.js、pnpm | Node.js 26.13+（[CI](.github/workflows/backend.yml) 使用 26.13.0）；pnpm 12.21.0，以 [`package.json`](package.json) 的 `packageManager` 为准 |
| Rust 宿主 | `rustc`、Cargo | `stable` 通道，项目使用 Rust 2024 Edition（[`Cargo.toml`](Cargo.toml)）；运行后端检查另需 `rustfmt` 和 Clippy |
| 原生编译 | C/C++ 工具链、`pkg-config`、Vulkan 开发库 | 需要 32 位和 64 位编译支持；Debian/Ubuntu 对应 `build-essential`、`gcc-multilib`、`pkg-config` 和 `libvulkan-dev` |
| 桌面调试 | Electron | 已测试 44 系列，确保系统 `electron` 在 `PATH` 中 |

### Building

首次检出时，将游戏资源仓库克隆到 `resource/`，供开发桌面直接读取：

```bash
git clone https://github.com/xiaobai01111/SSMT4-Linux.git
cd SSMT4-Linux
git clone https://github.com/xiaobai01111/SSMT4-Linux-resource.git resource
pnpm install --frozen-lockfile
pnpm dev cargo run
```

仅预览前端时运行 `pnpm dev`（默认地址 `http://localhost:3000`）。浏览器预览不能管理本地安装、下载任务或启动游戏。

生成静态前端并启动桌面：

```bash
pnpm generate
cargo run --locked -- desktop
```

静态前端位于 `.output/public/`。开发桌面默认把数据放在仓库内的 `.SSMT4-Linux/`，静态桌面和发行版则默认使用 `~/.SSMT4-Linux/`。`pnpm dev cargo run` 只临时启动桌面，不注册应用菜单或登录自启项，也不修改已有的 `.desktop` 文件。

在联网的 Linux x86_64 工作站上运行 `pnpm build:linux`，可在 `build/` 生成上述六种独立安装包。打包需要普通用户、可访问的 Docker Engine、Flatpak 1.14+ 和 Python 3.11+ 等依赖；详见 [Linux 打包要求](AGENTS.md#versioning-release-and-linux-packaging)。

## Star History

[![SSMT4-Linux 的 GitHub Star 历史](https://api.star-history.com/svg?repos=xiaobai01111/SSMT4-Linux&type=Date)](https://www.star-history.com/#xiaobai01111/SSMT4-Linux&Date)
