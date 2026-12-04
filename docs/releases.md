# 安装、升级与发行

快速安装见 [README](../README.md#安装与构建)，完整源码构建步骤见下文。Python 3.11 及以上仅用于开发和打包，已构建的 CLI 无需 Python 或 Rust；读取 Git 知识包仍需要 Git。

## 源码构建

需要 Rust stable 和 C 编译环境。在仓库根目录执行 `cargo install --locked --path apps/okf-cli` 可安装到 Cargo 的 `bin` 目录；该目录需加入 PATH。

仅构建独立可执行文件时执行：

```sh
cargo build --release --locked -p okf-cli
```

产物位于 `target/release/okf`，Windows 下为 `target/release/okf.exe`。使用 `okf build-info --format json` 可离线查看版本、Rust 目标平台和构建来源；开发检查见 [验证入口](verification.md#验证入口)。

### Windows 工具链

Windows 可选择 MSVC 或 GNU 工具链。使用 MSVC 时，需要安装 C++ Build Tools 和 Windows SDK。

使用 GNU 时，将便携式 MinGW GCC（例如 [w64devkit](https://github.com/skeeto/w64devkit)）的 `bin` 目录加入 PATH，然后为当前仓库选择 GNU Rust：

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu --profile minimal --component rustfmt,clippy
rustup override set stable-x86_64-pc-windows-gnu
cargo install --locked --path apps/okf-cli
```

## 下载与安装

当前 workspace 包版本为 `v0.5.0`；该版本发行说明见 [变更记录](../CHANGELOG.md#050--2026-12-04)。本版增加词法检索、快照分页和预算恢复，正文数据库继续使用 v2，候选派生数据继续使用版本 3；发行包能力以对应发行说明为准。不承诺任意版本间数据库兼容；升级前请备份运行目录。正式发布状态以 GitHub Releases 为准。

发行目标为 Windows x86_64 MSVC、Linux x86_64 GNU 和 macOS ARM64。Linux 要求 glibc 2.35 或更新版本；Windows 需要 VC/UCRT 运行库；macOS deployment target 为 14.0。实际验收环境为 Windows Server 2022、Ubuntu 22.04 和 macOS 15，最低系统版本尚未实机验证。

`v0.2.0` 在本地文件系统和公开 HTTPS Git 知识包支持之外，增加私有 HTTPS 凭据、SSH、子模块和 LFS 下载及内容读取。完整能力与限制见 [实现状态](architecture.md#实现状态)；这些新增能力不包含在历史 `v0.1.0` 附件中。确定性检索验收不代表真实 Agent 答案质量已经测量。

已发布版本从 [GitHub Releases](https://github.com/coolplayagent/okf-cli/releases) 下载。工作流产物或 Release 草稿不等同于正式发布。

选择与系统、CPU 和运行环境相符的 `okf-cli-VERSION-TARGET.zip` 及同名 `.zip.sha256`。`TARGET` 来自二进制内嵌的 Rust target，例如 `x86_64-pc-windows-msvc`、`x86_64-unknown-linux-gnu`、`aarch64-apple-darwin`。具体提供的平台以该版本附件为准；GNU Linux 包的系统运行库要求应在发布说明中注明。

先核对压缩包 SHA-256，再解压。Linux 可使用 `sha256sum -c FILE.zip.sha256`，macOS 可使用 `shasum -a 256 -c FILE.zip.sha256`。Windows 使用 `Get-FileHash FILE.zip -Algorithm SHA256`，与校验文件首列比较。将 `okf` 或 `okf.exe` 放入 PATH 中的目录；Unix 解压后必要时执行 `chmod +x okf`。

执行 `okf --version` 与 `okf build-info --format json` 核对版本和平台。`manifest.json` 记录版本、构建提交、源码是否有未提交修改、tag 和每个打包文件的哈希。构建时没有 Git 时来源字段为 null；正式 tag 包要求来源已知、源码干净且提交匹配。

## 0.5.0：词法检索与分页升级

从 0.4.0 升级不改变数据库格式，已有完整索引可直接用于 `--lexical` 及索引查询分页；知识文件变化后仍需显式 `sync`。新建或尚未同步的知识包需先同步，升级不会自动刷新绑定或索引。

索引查询未设置 `--max-scan` 时覆盖选定索引范围；实时扫描、同步与校验的默认扫描上限提高到 100000，可能增加耗时。结果分页需保持查询、筛选和扫描条件，索引更新后重新查询；具体规则见 [预算与分页](cli-contract.md#预算与分页)。消费 Skill 随二进制更新，升级方式见 [Skill 更名与升级](#skill-更名与升级)。

从 0.3.0 或更早版本升级时，仍需执行下述 v0.3 规范兼容迁移。

## 0.4.0：v0.3 规范兼容升级

升级到包含此改动的构建后，对每个知识包执行 `okf sync <名称>`。写入入口原子迁移旧正文数据库结构，保留原文，然后按当前文件分类与消费规则重建该包索引和候选数据。直接用只读命令打开旧 v1 库会返回 `INDEX_VERSION`；新结构中尚未重建的旧候选数据也会要求同步。源目录暂时离线时，应先恢复访问再同步；请保留旧版可执行文件和数据库备份以便继续使用旧快照。

新索引保留非概念 Markdown 的原文和存在信息，但不将其当作搜索候选或概念图节点。CLI 包版本不表示其支持的 OKF 规范版本；兼容规则见 [版本矩阵](cli-contract.md#版本兼容矩阵)。

v2 快照还记录目录库存，以保证离线回退不会越过实际存在的目录。早期开发构建生成的 v2 快照没有该字段时，原文仍可读取；依赖旧版路径回退的图导航会提示 `INDEX_INVENTORY_MISSING`，重新 `sync` 后恢复。

## 0.4.0：审核等级修复

0.4.0 已修复 [#39](https://github.com/coolplayagent/okf-cli/issues/39)：历史审核以及缺少或具有非法时间的事件不再提升审核等级，筛选结果可能因此减少。具体规则与诊断见 [派生与覆盖](cli-contract.md#派生与覆盖)。该修复包含在 0.4.0 构建中。

正文索引保存原文，候选索引保存完整 frontmatter，查询时重新派生等级；倒排词项不含审核等级。单独的审核修复不要求重建索引，但当前源码同时包含上述 v0.3 规范兼容改动，升级时仍须逐包 `sync`。

## 0.2.0 升级注意事项

完整变更见 [变更记录](../CHANGELOG.md)。从 `0.1.0` 升级时注意以下变化：

- Skill 改为入口与按需命令参考两层：`SKILL.md` 链接 `references/cli-workflows.md`。新构建的 `skill install`、CLI 包和独立 Skill ZIP 均包含两份文件；安装不覆盖任一已有目标。升级请先安装到新目录，再合并定制。旧二进制不会自动获得新参考文件。

- 候选派生数据升级至版本 2，正文数据库仍为 v1，响应策略名仍为 `candidates-v1`。升级后对需要候选检索的知识包重新执行 `okf sync NAME`；普通路径检索和索引原文读取仍可使用。旧程序写入索引后应再次同步，不承诺派生数据双向兼容。
- 新增绑定将 `file:PATH` 凭据路径保存为绝对路径。已有相对路径不会自动迁移；先按原调用目录确认实际凭据文件，再将绑定中的引用改为绝对路径，避免从其他目录刷新时解析到不同文件。

当前实现范围见 [实现状态](architecture.md#实现状态)，验收边界见 [验证方法](verification.md#自动化与验收边界)。

## 升级与回退

先阅读随包的 [变更记录](../CHANGELOG.md)，保留旧二进制，再校验和替换程序。知识包保持只读，程序替换不会自动刷新 Git 绑定或同步正文索引。涉及配置或数据库格式的版本应先备份运行目录，再按该版本迁移说明操作；当前不承诺任意版本间数据库向后兼容。

内置消费 Skill 随二进制发行。升级 Skill 时，先安装到新目录，对比并合并已有定制；`skill install` 保留防覆盖行为。

### Skill 更名与升级

2026-10-27 重建的 `v0.1.0` 将消费 Skill 从 `okf-consume` 更名为 `okf-cli`：源码与新构建包中的路径为 `skills/okf-cli/SKILL.md`，文件 frontmatter 为 `name: okf-cli`，并新增独立 Skill ZIP。此次重建更新了 `v0.1.0` 标签；此前下载的同版本包可能仍使用旧名称，需通过 `build-info` 的来源提交和发行附件哈希区分。CLI 可执行文件仍为 `okf`，知识包绑定和数据库格式不受此改名影响。

从当前源码重新构建并使用新二进制执行：

```sh
okf skill install .agents/skills/okf-cli
```

确认安装文件中的 `name: okf-cli`，将旧目录中的定制合并到新文件，再更新 Agent 配置或提示中的 Skill 名称与路径。确认新 Skill 可用后，将旧目录移出 Agent 的技能发现目录，避免同时加载两份。安装命令不会自动迁移或删除旧目录；目标已有 `SKILL.md` 时会拒绝覆盖，可先安装到临时目录后比较合并。使用旧二进制安装到新目录仍会得到旧名称。

## 本地发行验收

```sh
cargo build --release --locked -p okf-cli
python -m pip install -r scripts/requirements-test.txt
python scripts/check_delivery.py target/release/okf
```

Windows 使用 `target/release/okf.exe`。验收范围见 [验证入口](verification.md#验证入口)，包括索引完整性与修复、有限预算评测，以及解压包的哈希、构建信息、内置 Skill 和独立运行检查。产物位于 `target/dist`，本地开发包允许记录 `source_dirty: true`。

准备正式版本时，先统一 workspace 版本、Cargo.lock、`skills/okf-cli/SKILL.md` frontmatter 中的 `version` 与变更记录，提交到干净工作区，再创建对应 `vVERSION` tag。CLI 集成测试 `installed_skill_version_matches_binary` 会安装内置 Skill，核对其声明版本与 workspace 包版本、`build-info` 一致；该测试随现有三平台 CI 执行。带 tag 验收：

```sh
cargo build --release --locked -p okf-cli
python scripts/check_delivery.py target/release/okf --tag vVERSION
```

此处 `vVERSION` 为占位符，必须替换成实际版本。提交并创建 tag 后，重新执行上述 Release 构建，再进行带 tag 验收，确保二进制记录的是干净工作区的当前提交。脚本要求 tag、当前 HEAD、二进制构建提交一致，并拒绝版本、平台或内置 Skill 不匹配的包。

打包和解压校验使用显式检查，Python `-O` 模式也会执行。`check_delivery.py` 包含两种模式下的拒绝场景，覆盖版本、平台、tag、内置 Skill、归档哈希及校验文件名、路径、重复条目、文件清单和内容哈希。

## 发布流程

每次构建在三平台验收成功后，额外生成 `release-downloads` 工作流产物，包含三个原有 CLI ZIP、`okf-cli-skill-VERSION.zip`、四份对应的 `.zip.sha256`、`release-set.json` 及 `SHA256SUMS`。汇总拒绝缺失或多余的平台包、校验和错误、文件清单不一致、不同提交、脏源码和 tag 不匹配；分支构建也要求所有包来自同一干净提交。`release-set.json` 记录四个下载包的哈希及来源，`SHA256SUMS` 覆盖其他全部附件。下载后可运行 `sha256sum -c SHA256SUMS`（macOS 使用 `shasum -a 256 -c SHA256SUMS`）。这些校验和用于完整性检查，不是发布者签名。

Agent 用户可将独立 Skill ZIP 解压到技能目录，得到 `okf-cli/SKILL.md`、按需命令参考 `references/cli-workflows.md` 和 `assets/` 下的 Windows x64、Linux x64、macOS ARM64 二进制，无需先安装 Rust、Python 或将 `okf` 加入 PATH。Skill 按宿主平台选择随包二进制，并保留用户项目工作目录。Unix 解压后若执行位丢失，执行 `chmod +x`；Git 和系统运行库要求与 CLI 包相同。`okf skill install` 仍只安装指令文件，完整离线包应直接解压。

本地汇总已通过平台验收的三个包（输入目录只放 ZIP 及其 `.sha256`，输出目录必须为空）：

```sh
python scripts/assemble_release.py INPUT_DIR OUTPUT_DIR --commit SOURCE_COMMIT
```

正式 tag 包追加 `--tag vVERSION`。该步骤验证归档内容与来源，不在汇总主机执行其他架构的程序。汇总后工作流还会在三个原生平台分别运行 `python scripts/verify_skill_package.py SKILL_ZIP`，核对 Skill 内文件哈希、二进制构建信息与内置指令，并在不含编译工具的 PATH 下执行冒烟验收；三平台均通过后才允许创建草稿。

`Package binaries` 工作流在 tag 推送和手动运行时生成三平台产物；tag 构建自动执行上述严格校验。手动运行时选择版本 tag 并启用 `create_draft`，三平台验收通过后才创建带附件的 GitHub Release 草稿。分支运行不能创建草稿。工作流不会覆盖已存在的同名 Release，也不自动发布草稿。

草稿附件来自汇总验证后的 `release-downloads`。正式发布前检查草稿附件、支持平台、系统依赖和变更说明，再单独发布。打包与汇总任务均使用只读仓库权限；创建草稿的任务单独获得 contents 写权限。

## 升级验收

`python scripts/check_upgrade.py BEFORE AFTER` 验证兼容数据库格式的二进制替换与回退。0.4.0 从 v1 正文库升级时追加 `--migrate-v1`：先备份旧运行目录，确认新程序只读访问旧库返回 `INDEX_VERSION` 且旧程序仍可读取；恢复源目录后执行 `sync`，验证 v2 数据库、离线原文和候选检索；最后恢复备份并使用旧程序复核绑定与原 generation。回退必须恢复旧数据库备份，不能直接让旧程序读取已迁移的库。CLI 子进程 PATH 不包含编译工具；Python 仅驱动验收。该流程验证指定二进制对和数据库格式，不承诺任意版本间可回退。

## 固定发行基线

打包工作流固定 Rust 1.99.1，并使用以下平台标签。标签来自 [GitHub runner 镜像清单](https://github.com/actions/runner-images#available-images)；平台补丁镜像仍会更新，因此这不构成逐字节可重现构建。

| Rust target | 构建及验收环境 | 自动依赖检查 |
| --- | --- | --- |
| `x86_64-unknown-linux-gnu` | Ubuntu 22.04 | `readelf` 检查 glibc 符号版本不高于 2.35，并记录动态库 |
| `x86_64-pc-windows-msvc` | Windows Server 2022 | 读取 PE 导入表，记录 VC/UCRT 与系统 DLL |
| `aarch64-apple-darwin` | macOS 15 ARM64 | 设置 deployment target 14.0，使用 `otool` 检查并记录系统库 |

`python scripts/check_runtime.py BINARY OUTPUT.json` 输出实际二进制的构建信息、检查宿主和依赖。Windows GNU 开发构建也可检查，但标记为非发行目标。Windows 桌面最低版本、缺少 VC 运行库的机器以及 macOS 14 的实际运行尚未验证，报告保留 `minimum_os_verified: false`。

工作流另行构建固定基线 `cae1cff309941735326fcdb79b953c640150ae23`，在各平台执行升级、离线读取和回退。运行库报告随验收产物上传。
