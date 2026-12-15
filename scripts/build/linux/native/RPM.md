# SSMT4-Linux 的 RPM 构建与验收

适用于 Fedora 44 x86_64。安装与 SRPM 重建可以在任意空目录进行。从可信项目副本取得独立的 [verify-rpm.sh](verify-rpm.sh) 即可，无需克隆仓库。以下示例将验签脚本放在当前目录。维护者打包时使用项目根目录。

源码包会重新编译本项目的 Rust 程序并生成 Nuxt 前端。第三方材料包含 Cargo 依赖源码、按锁文件安装的前端依赖（含原生模块）、官方 Node.js 和 Electron 二进制归档。Node.js 仅用于构建。请在分发前核对[项目许可证](../../../../LICENSE)及第三方许可。这里说明的是项目自行分发的 RPM，未申请 Fedora 官方收录。

## 从已签名的发布材料安装

普通用户只需在新目录 `signed/` 中放入同一次发布的四个文件，分别为 `*.x86_64.rpm`、`release-key.asc`、`SHA256SUMS` 和 `SHA256SUMS.asc`。从可信渠道独立确认发布主密钥指纹（40 位十六进制字符），使用可信项目副本里的验签脚本。不能用下载目录内的公钥自行确定信任。验签失败时停止。

```bash
sudo dnf install gnupg2
read -r -p '发布主密钥指纹 ' fingerprint
bash ./verify-rpm.sh ./signed "$fingerprint" --binary &&
  sudo rpmkeys --import ./signed/release-key.asc &&
  sudo dnf --setopt=localpkg_gpgcheck=True install ./signed/*.x86_64.rpm &&
  SSMT4-Linux --version
```

安装成功后运行 `SSMT4-Linux`。导入公钥会将它加入系统 RPM 信任库。升级前备份个人数据，对新目录重新验签后执行 `sudo dnf --setopt=localpkg_gpgcheck=True upgrade ./signed/*.x86_64.rpm`。用 `sudo dnf remove ssmt4-linux` 卸载，个人目录留在原处。若发生过数据库迁移，不要直接降级覆盖原数据。

## 从源码构建

**已有发布附件时直接重建。** 下载 `*.src.rpm` 和上述三份验签材料到 `signed/`，独立核实主密钥指纹后执行下面的命令。验签通过后进入第 2 步。SRPM 内含匹配的 SPEC 和源码归档，单独发布的 SPEC 便于查阅和修改。

```bash
sudo dnf install gnupg2
read -r -p '发布主密钥指纹 ' fingerprint
bash ./verify-rpm.sh ./signed "$fingerprint" --source &&
  sudo rpmkeys --import ./signed/release-key.asc
```

### 1. 在联网环境准备源码包

自行准备源码包时，在含 `release-resource.rev` 的公开提交上安装 [Node.js 26.13.0](https://nodejs.org/en/blog/release/v26.13.0) 和 npm，并按项目指定版本安装 pnpm。现有的 Cargo、pnpm、Electron 缓存可复用。每次选择新的输出目录。

```bash
sudo dnf install git cargo rust rpm-build tar gzip jq python3 curl unzip
npm install --global "$(node -p 'require("./package.json").packageManager')"
bash scripts/build/linux/native/source-rpm.sh "$PWD/build/rpm-source"
(cd build/rpm-source && sha256sum --check --strict SHA256SUMS)
```

脚本读取 Git HEAD 中的文件、`.version` 和固定的资源提交。没有匹配的本地资源仓库时自动获取公开提交。开发分支没有固定文件时，可显式追加 `--local` 使用独立的 `resource/` 仓库 HEAD，仅供测试。两个仓库的未提交应用代码和资源都不会进入源码快照。归档内的 `application.rev` 和 `release-resource.rev` 分别记录两仓提交。

输出包含可独立使用的 `ssmt4-linux.spec`、同版 `.tar.gz`、`.src.rpm` 和 `SHA256SUMS`。普通摘要仅用于核对文件一致性。请单独保管本次构建材料。若发布方提供签名，先按上一节验签。

### 2. 在干净的 Fedora 环境重建

先装齐构建依赖，之后可以断网。下例的 `src` 指向自己准备的目录。用已验签的外部包时改成 `src="$PWD/signed"`。建议使用新的构建目录，避免与其他版本混用。

```bash
sudo dnf install rpm-build cargo rust gcc gcc-c++ make pkgconf-pkg-config \
  glibc-devel.i686 libgcc.i686 libatomic.i686 libatomic.x86_64 vulkan-headers xz tar gzip \
  jq unzip python3 findutils grep sed
src="$PWD/build/rpm-source"
mkdir -p build
top=$(mktemp -d "$PWD/build/rpmbuild.XXXXXXXX")
rpmbuild --define "_topdir $top" --rebuild "$src"/*.src.rpm
ls "$top"/RPMS/x86_64/*.rpm
```

若本机 RPM 6 拒绝自己刚生成的未签名 SRPM，可直接使用第 1 步生成的 SPEC 与归档。使用已验签的发布附件时，如需编辑 SPEC，可先运行 `rpm -i --define "_topdir $top" "$src"/*.src.rpm`，使用 `$top/SPECS` 和 `$top/SOURCES` 内的文件。

```bash
rpmbuild -ba --define "_topdir $top" --define "_sourcedir $src" "$src/ssmt4-linux.spec"
```

使用输出目录中的 SPEC，它已写入版本和源码构建开关。源码包里的 Node 和 Electron 都会再次核验摘要，缺失或不匹配时需要重新准备。

## 维护者打包

在已提交 `release-resource.rev` 的发布候选上运行 `pnpm build:linux`。需要常规 Linux 打包环境及 Cargo、diffutils、gzip。脚本核对工作区和已冻结的资源，从固定提交生成 SRPM，再在断网 Fedora 容器中重建 RPM。任一步出错都会停止。其他五种安装包仍使用共享安装树。

在本地 `master` 上直接运行 `pnpm build:linux`，默认生成六个安装包和 RPM 源码材料。没有 `release-resource.rev` 时，源码包使用主仓和 `resource/` 各自的当前提交。请先提交主仓构建输入，并确保随包资源与资源仓提交一致。本地构建仅供验证，公开发布仍使用固定资源的候选提交。

其他未固定资源的开发分支默认只生成六个安装包。需要源码材料时运行 `pnpm build:linux --local-rpm`。发布候选不接受此选项。

二进制包仍在 `build/SSMT4-Linux_<版本>_x86_64.rpm`。同版的 `build/SSMT4-Linux_<版本>_rpm-source/` 内只有 SPEC、SRPM 和内部摘要清单。临时归档随构建目录清理。只使用本轮成功产出的文件。

## 签名与自动验收

仅在维护者控制的签名机执行以下命令。使用本机 GnuPG 中的发布密钥，指定本轮产出的唯一二进制包。脚本核对 SRPM 中的文件和二进制包记录的源码摘要，在新目录中签署两种 RPM 及摘要清单，并在临时 RPM 数据库内验签。不会推送或创建 Release。

```bash
sudo dnf install rpm-sign gnupg2 diffutils
version=$(jq -er .version .version)
src="$PWD/build/SSMT4-Linux_${version}_rpm-source"
binary="$PWD/build/SSMT4-Linux_${version}_x86_64.rpm"
signed="$PWD/build/SSMT4-Linux_${version}_signed"
read -r -p '签名主密钥指纹 ' fingerprint
bash scripts/build/linux/native/sign-rpm.sh "$src" "$binary" "$signed" "$fingerprint" &&
  bash scripts/build/linux/native/verify-rpm.sh "$signed" "$fingerprint"
```

确认签名目录中的六份附件为 `*.x86_64.rpm`、`*.src.rpm`、`ssmt4-linux.spec`、`release-key.asc`、`SHA256SUMS`、`SHA256SUMS.asc`。只将这六份 RPM 相关文件原名加入同一 Release 草稿。内部摘要清单、未签名 RPM 和重复源码归档不上传。标签流程中的轻量桌面包是另一种安装方式。

[持续集成](../../../../.github/workflows/rpm.yml)在独立容器断网重建，检查预发布版升级、卸载、权限和临时签名。另在干净的 Fedora 环境强制 DNF 验签，解析安装依赖，再以普通用户检查实际窗口。CI 只用临时密钥，无发布权限。

本地专项检查可用以下命令。安装事务测试仅使用临时根目录和合成文件，需要可用的用户命名空间。最后一条要求已经安装待测 RPM、Xvfb、xauth、xdotool 和 dbus-daemon。

```bash
bash tests/packaging/test-rpm.sh
bash tests/packaging/test-linux-rpm.sh
bash tests/packaging/test-rpm-signing.sh "$src" "$binary"
bash tests/packaging/check-rpm-window.sh
```
