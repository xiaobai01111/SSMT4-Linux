# SSMT4-Linux Git 与 GitHub 规范

## 分支与合并顺序

两仓分别执行以下规则，适用于维护者及所有 AI 开发任务。外部贡献者通过 PR 提交，维护者负责把采纳的修改纳入本地开发线。

| 分支 | 位置与期限 | 职责 |
| --- | --- | --- |
| `main` | 本地及 GitHub，长期 | 默认公开分支，保留已验收的发布历史 |
| `master` | 仅本地，长期 | 开发主分支，接收通过验收的 `development` |
| `development` | 仅本地，长期 | 功能、接口、重构、文档及开发集成 |
| `test` | 仅本地，长期 | 独立测试、覆盖率、性能基准和检查工具 |
| `feature` | 仅本地，长期 | Bug、异常和兼容性修复，含对应回归测试 |
| `release` | 仅本地，按发布周期准备 | 整理待公开快照，构建并验证交付内容 |
| `hotfix` | 按需，默认本地 | 隔离已发布版本的紧急修复 |
| `pr/*` | 按 PR 临时使用，本地或经授权推送 | 审核和验证外部贡献，保留来源和署名 |

### 日常开发必须走完以下路径

| 任务 | 必须依次合入 |
| --- | --- |
| 功能、接口、重构、文档 | `development → master` |
| Bug 修复 | `feature → development → master` |
| 独立测试与覆盖率 | `test → development → master` |

1. **开工前确认仓库和基线。** 查看 `git status --short --branch`、`git branch -avv` 和 `git worktree list`。首次从本地 `master` 建立 `development`，从已同步的 `development` 建立 `feature` 或 `test`。复用分支前检查双方独有的提交。遇到同名路径冲突（如 `feature/*` 占用 `feature`）、未验收提交或他人改动时，先隔离工作或报告冲突，禁止擅自改名、删除或覆盖。
2. **按任务选择入口。** AI 需要独立分支时，从对应任务路径的首个分支创建临时分支，例如 `codex/fix-download`。完成后必须先合回该入口，再逐级合入。功能开发走 `codex/add-library → development → master`，缺陷修复走 `codex/fix-download → feature → development → master`。禁止直接从临时分支合入 `master`、`release` 或 `main`。
3. **逐项提交并验收。** 每个独立逻辑单元通过适用检查后，在当前工作分支自动提交一次，再开始下一项。配套测试随功能或修复提交。合并前检查待纳入的全部差异，能快进时使用 `git merge --ff-only <来源分支>`。分叉时先核对双方改动，保留历史合并并复验。不得夹带无关工作或绕过失败的检查。
4. **验证归并结果。** 合并前记录任务提交 SHA，每一步在目标分支执行 `git merge-base --is-ancestor <来源提交> HEAD`，退出码必须为 0。最后核对任务提交同时出现在 `development` 和本地 `master` 历史中。合并受阻时保留分支并报告原因，不能把只在临时分支上的工作标为完成。
5. **交付并清理。** 汇报仓库、任务提交、合并路径和实际检查结果。清理临时分支或工作树前，确认没有未提交改动和未合入的工作，遵守删除授权。长期分支保留。

### 提交与审核

- 标题采用 `类型(作用域): 简体中文摘要`，例如 `fix(下载): 修复暂停后重复创建任务`。正文按需说明原因、影响和验证结果。
- 日常类型为 `feat`、`fix`、`refactor`、`perf`、`style`、`test`、`docs`、`build`、`ci`、`chore`、`revert`。合并提交用 `merge`，公开同步用 `sync`，版本发布用 `release`。
- 暂存时明确指定路径或片段，提交前检查 `git diff --cached` 和 `git diff --cached --check`。不得提交凭据、私人配置、运行日志、安装包或无关改动。
- 一个 PR 对应一个目标，外部贡献从 Fork 向 `main` 提交。说明行为变化、相关 Issue、已执行的检查和未验证项，界面有变化时附截图。维护者在 `pr/<编号>` 核验，按任务类型将采纳的补丁纳入上述开发流程，保留作者和 PR 编号。公开同步前核对 `main` 上已接受的贡献，防止覆盖。
- 未经明确授权，不得改写、压缩已有提交，删除分支或标签，强制推送，或执行远程写操作。开发任务的授权仅覆盖本地开发提交与归并。同步源码、推送、打标签和公开 Release 各按授权范围执行。

## 从开发主线交付到公开分支

**常规顺序为 `master → release → main`。** 两仓的 `master` 和 `main` 各有独立历史。第一步按快照交接，第二步在发布历史上快进合并。禁止强行合并无关历史或把本地开发历史推到 GitHub。

1. 获准同步或发布后，记录已验收的 `master` 提交。核对远程 `main` 最新提交和本地差异，保留远程新增内容。以对齐后的 `main` 为本轮 `release` 基线，已有未交付候选时先核实，禁止强制重置。
2. 在 `release` 上准备验收快照，逐项核对与 `master` 的差异。只允许已确认的发布专用文件和需保留的公开变更。在 `release` 上将本轮变更整理成一条候选提交，正文记录来源 SHA 和例外。仅同步源码时使用 `sync`，不打版本标签、不创建 Release。
3. 在候选提交上完成验证。再确认远程基线未变，在本地 `main` 执行 `git merge --ff-only release`，核对 `main` 与 `release` 指向同一提交后按授权推送。远程有新增提交时停止，先纳入变化并重新验收。
4. 紧急修复从受影响的公开提交建立 `hotfix`，修复补丁必须先经 `feature → development → master` 验证归并，再将该补丁单独移植到 `hotfix`，经 `release` 交付到 `main`。不得将未发布功能带入紧急版本。已发布版本保留原标签，以新的修复版本交付。

## 主程序检查与 GitHub Releases

- 按改动执行 `pnpm check:frontend`、`pnpm check:backend` 和相关专项检查，翻译改动执行 `pnpm check:i18n`。源码提交须通过项目质量门槛。仅修改文档时核对链接、内容一致性和 Git 差异。
- 发布前先确认[资源仓库](https://github.com/xiaobai01111/SSMT4-Linux-resource)已公开的资源提交。`release-resource.rev` 记录其完整 40 位小写 SHA。仅同步源码也须保留有效的固定文件，后端 CI 依赖它。正式打包须核对本地冻结的资源内容与固定提交一致。
- 版本与发布说明取自候选提交的 [`.version`](.version)。用 `v<version>` 标记最终的 `main` 提交，标题为 `SSMT4-Linux v<version>`。正式版如 `v1.1.0`，预发布版如 `v1.1.0-alpha.1`、`v1.1.0-beta.1`、`v1.1.0-rc.1`。预发布须勾选 Pre-release，不设为 Latest。
- 正文按新增、修复、移除的顺序列出用户能感知的变化，省略空组。明确升级风险、已知限制和安装选择。先在草稿中核对版本、正文及全部附件，再按授权公开。
- 由本地构建并验证 DEB、RPM、Arch、AppImage、Flatpak、Snap 和 Windows 桥接器 EXE。安装包上传至同一主仓 Release，禁止提交到 Git 历史。发布后核验下载与版本检测，不得静默替换附件。

**标签与附件。** [标签工作流](.github/workflows/release.yml)收到 `v*` 后将轻量桌面包放入 Release 草稿。按 [RPM 构建与验收](scripts/build/linux/native/RPM.md)加入本地验签通过的安装包、SRPM、SPEC 和验签材料，避免再上传未签名的同版 RPM 或 SRPM 内已有的源码归档。补齐其余附件并完成核对后，仍须单独获准才能公开。推送前核对远端标签所指提交的工作流已包含 `--draft`，旧版工作流会直接公开。
