# Gerrit Push for OpenIDEA

一个 OpenIDEA 插件：把当前分支的提交直接推到 Gerrit 评审（`refs/for/<目标分支>`），提供类似 IDEA Gerrit 插件的**代码推送窗口**——自动组装 ref、填写审核人 / 抄送人 / Topic / Hashtags / WIP，并展示推送结果。

只包含推送窗口的主要功能；Code Review 界面（Change 列表、打分、评论、提交队列）仍请使用 Gerrit 网页。

![推送窗口](docs/push-dialog.png)

![推送结果](docs/push-result.png)

## 功能

- **自动组装 `refs/for/…`**：默认目标分支**跟随当前分支**（当前在 `feature-6.7` 时生成 `refs/for/feature-6.7`，在 `master` 时生成 `refs/for/master`），可手动修改；detached HEAD 时回退到 `master`。自动附带 `%r=…,cc=…,topic=…,hashtag=…,wip|ready` 等 Gerrit push options。
- **提交列表**：按 `<remote>/<目标分支>..HEAD` 列出待推送提交（最多 100 个）；可按“推送到哪个提交”只推前面一部分（所选提交及其更早提交）。
- **Change-Id 检查**：逐条标注是否带 `Change-Id` 页脚；缺少时给出 `commit-msg` 钩子安装命令，并要求勾选确认才允许继续推送。
- **审核人 / 抄送人**：审核人写入 `r=`，抄送人写入 `cc=`，支持邮箱或 Gerrit 用户名，逗号 / 分号 / 空格分隔，自动去重。
- **Topic / Hashtags / WIP / Ready**：可选，自动做 ref 安全字符转义。
- **推送前预览**：实时显示组装后的 ref 与完整 `git push` 命令，可一键复制。
- **推送反馈**：展示 `git push` 原始输出；提取 Change 链接；对常见失败（缺少 Change-Id、no new changes、认证失败、Change 已关闭、非快进等）给出中文原因提示。
- **记住偏好**：上次的仓库、远端、审核人、抄送人、Topic、Hashtags、推送状态保存在插件本机存储中（目标分支每次按当前分支带出）。
- **工作区提醒**：有未提交改动或 detached HEAD 时给出提示。

## 环境要求

- OpenIDEA 0.1.60 或更新版本（插件 API `^1.23`；窗口使用 `contributes.dialogs`，页面通过 `window.openidea` 与插件通信）。
- 本机可执行 `git`（插件通过 `process:git` 调用系统 git），且本机 git 已具备推送 Gerrit 的凭据（SSH Key / credential helper）。
- 目标仓库的 Gerrit 允许通过 `refs/for/<branch>` 推送评审；推送账户需要有对应权限。

## 安装

`dist/plugin.wasm` 已随仓库构建好，可直接安装：

1. 打开 **Settings › Plugins**。
2. 齿轮菜单 › **Install Plugin from Package File…** 选择 `dist/dztan.gerrit-push-0.1.1.oiplugin`；或 **Install Plugin from Disk…** 选择 `openidea-gerrit-push` 文件夹（含 `plugin.toml` 与 `dist/plugin.wasm`）。
3. 在权限弹窗中允许：`project.read`、`vcs.read`、`process:git`、`storage`，以及可选的 `clipboard`（复制按钮使用）。
4. 若通过 `openidea-plugin link` 链接开发，则把本文件夹加入 `links.json` 后在 **Settings › Plugins** 中 **Review Permissions…** 允许即可。

## 使用

打开一个已信任的项目，然后任选一种方式打开窗口：

- **分支菜单（推荐）**：点击顶部工具栏的当前分支（如 `master`）打开分支弹窗，点 **推送到 Gerrit…** —— 它和原生的 **更新项目… / 提交… / 推送…** 在同一个菜单里（插件的 `git.branches.popup` 集成）；
- 菜单 **Tools › 推送到 Gerrit…**；
- Find Action（`Ctrl+Shift+A`）搜索 `Gerrit Push`；
- 快捷键 `Ctrl+Alt+Shift+G`（macOS 为 `Meta+Alt+Shift+G`，可在 Keymap 中修改）。

### 把按钮固定到顶部工具栏左侧（可选）

插件 API 的 `mainToolbar` 入口只能排在工具栏右侧（搜索 / 设置附近），插件无法直接把按钮插到左侧分支控件旁；因此本插件默认只提供分支菜单入口。想要一个常驻在红框位置（分支控件右侧）的按钮，可以一次性在 IDE 里添加：

1. 右键顶部标题栏 → **Customize Main Toolbar**（或设置齿轮 › Customize Main Toolbar）；
2. 在 **Left** 列表里选中 **VCS Widget**（当前分支所在的那一项）；
3. 点击工具栏上的 **+**（Add…），搜索 `Gerrit`，选中 **推送到 Gerrit…**，它会插入到所选条目之后；
4. 用箭头微调顺序后点 **OK**。

布局保存在全局设置 `appearance.mainToolbar`，以后升级插件仍然有效。

窗口里：

1. **推送目标**：选择仓库（项目内有多个 Git 仓库时出现下拉）、远端、目标分支（默认是当前所在分支，例如当前分支 `feature-6.7` 时自动填入 `feature-6.7`；也可输入或从建议中选择）。窗口立刻显示组装后的推送引用。
2. **提交**：默认选中最新提交（即推送全部领先提交）。点击列表中更早的提交，则只推送该提交及其之前的提交。右侧徽标提示每条提交是否带 `Change-Id`。
3. **评审设置**：填写审核人（reviewers）、抄送人（CC）、Topic、Hashtags，选择是否标记 WIP / Ready。
4. 点击 **推送到 Gerrit**（或 `Ctrl+Enter`）。成功后显示 Change 链接与完整 Git 输出；失败时显示中文原因与原始输出，可点 **返回修改** 调整后重试。

### 审核人 / 抄送人格式

- 支持 `alice@example.com` 这样的邮箱，也支持 `bob` 这类 Gerrit 用户名（账号 ID）。
- 允许字符：ASCII 字母、数字及 `. _ % + - @`；多个用逗号、分号或空格分隔。
- 审核人对应 `r=<value>`，抄送人对应 `cc=<value>`；重复项自动去掉（不区分大小写）。

### ref 组装规则

| 表单 | ref 片段 |
| --- | --- |
| 目标分支（默认 = 当前分支，如 `feature-6.7`） | `refs/for/feature-6.7` |
| 手动改为 `master` | `refs/for/master` |
| 审核人 `alice@example.com, bob` | `r=alice@example.com,r=bob` |
| 抄送人 `carol@example.com` | `cc=carol@example.com` |
| Topic `driver/i42` | `topic=driver/i42` |
| Hashtags `stable-fix, perf` | `hashtag=stable-fix,hashtag=perf` |
| 推送状态 WIP / Ready | `wip` / `ready` |

示例：

```text
git push origin HEAD:refs/for/feature-6.7%r=alice@example.com,r=bob,cc=carol@example.com,topic=driver/i42,wip
```

- 目标分支可以带 `refs/heads/` 或 `refs/for/` 前缀，会自动去掉；只接受分支名（如 `master`、`release/7.0`）。
- Topic / Hashtags 中不安全的字符会按 UTF-8 做 `%XX` 转义（保留字母数字与 `- _ . /`）。
- 选定“推送至某个提交”时，refspec 源端使用该提交的完整 SHA（如 `9f3c2ab…:refs/for/master…`），否则使用 `HEAD`。

## 权限说明

| 权限 | 用途 |
| --- | --- |
| `project.read` | 读取项目根路径，用于定位仓库 |
| `vcs.read` | 通过 IDE 的 VCS 映射发现项目内 / 外层的 Git 仓库根目录（失败时回退到 `git rev-parse --show-toplevel`） |
| `process:git`（高风险） | 调用本机 `git` 读取远端 / 分支 / 提交并执行 `git push` |
| `storage` | 记住表单偏好 |
| `clipboard`（可选） | 页面“复制”按钮写入系统剪贴板；未授权时回退到 `document.execCommand('copy')` |

插件不会访问网络、不会读写项目文件；所有 Git 操作都由本机 `git` 完成，凭据沿用系统 git 配置。

## 已知限制

- **Change-Id 不会自动生成**：插件只检查并给出 `commit-msg` 钩子安装提示；请先在仓库安装 Gerrit 的 `commit-msg` 钩子，缺少时执行 `git commit --amend --no-edit`。
- **目标分支建议列表来自本地 remote-tracking refs**（如 `refs/remotes/origin/*`）；远端新分支未 `git fetch` 时可直接手动输入分支名。
- **单次推送约 60 秒上限**：插件在宿主 `task` 内执行 `git push`（宿主对带 task 的调用给 60 秒预算）；特别大的仓库或很慢的网络可能超时。
- **不提供 Review 功能**：查看 Change、打分、评论等请到 Gerrit 网页；结果页会列出推送输出中的 Change 链接，可复制后打开。
- 窗口是模态对话框，不能同时开多个；重新执行命令会让已打开的窗口刷新仓库状态。
- 项目根目录不是 Git 仓库时，依赖 IDE 的 VCS 仓库映射（`vcs.read`）找到子目录仓库；若 IDE 未识别，请在项目根目录执行一次 `git` 操作或直接用包含 `.git` 的目录作为项目打开。

## 开发

```text
openidea-gerrit-push/
├─ plugin.toml                 插件清单（id: dztan.gerrit-push，API ^1.23）
├─ Cargo.toml
├─ src/lib.rs                  插件入口、对话框消息协议、状态构建、推送与结果处理
├─ src/gerrit.rs               refs/for 组装、参数校验、转义（纯逻辑 + 单测）
├─ src/git.rs                  git 调用与输出解析（纯逻辑 + 单测）
├─ web/index.html              推送窗口页面
├─ web/app.js                  窗口交互（无构建工具、无外部依赖）
├─ web/styles.css              跟随 IDE 主题的样式
├─ vendor/openidea-plugin/     OpenIDEA Rust SDK v0.1.60（API 1.23，随仓库 vendored，含 WIT）
└─ dist/plugin.wasm            构建产物
```

### 构建与测试

```powershell
# 需要 Rust 与 wasm32-wasip2 目标
rustup target add wasm32-wasip2
cd openidea-gerrit-push
cargo test
cargo build --release --target wasm32-wasip2
Copy-Item target/wasm32-wasip2/release/openidea_gerrit_push.wasm dist/plugin.wasm -Force
```

仓库里 vendored 的 SDK 来自 `l0ng-ai/openidea` 标签 `v0.1.60`（`sdk/rust/openidea-plugin` 与 `wit/`），离线即可构建；升级时替换 `vendor/openidea-plugin` 并同步调整 `plugin.toml` 的 `engines.openidea`。

若已安装 `openidea-plugin` CLI，也可以 `openidea-plugin build` / `openidea-plugin link` / `openidea-plugin check`。

### 通信协议（web 页面 ↔ 插件）

页面通过 `openidea.postMessage(JSON.stringify(...))` 发送，插件通过 `host::post_view_message("push", …)` 回复，消息均带 `op`：

| 方向 | op | 说明 |
| --- | --- | --- |
| 页面 → 插件 | `ready` | 页面加载完成，请求初始状态 |
| 插件 → 页面 | `state` | `reason: init/refresh`，包含仓库、远端、分支、提交、Change-Id 标记、提示等 |
| 页面 → 插件 | `refresh` | 切换仓库 / 远端 / 目标分支或点击刷新，重新读取状态（带 `id` 防止乱序） |
| 页面 → 插件 | `preview` | 校验表单并返回组装后的 ref 与命令预览 |
| 插件 → 页面 | `preview` | `destination`、`command` 或 `error` |
| 页面 → 插件 | `push` | 执行 `git push` |
| 插件 → 页面 | `push-result` | `ok`、`summary`、`error`、`output`、`links`、`exitCode`、`durationMs` 等 |
| 插件 → 页面 | `reload` | 再次执行打开命令且窗口已打开时，通知页面刷新状态 |

## 故障排查

| 现象 | 处理 |
| --- | --- |
| 窗口提示“未在当前项目中找到 Git 仓库” | 确认项目已信任，且项目根目录或子目录是 Git 仓库；必要时把包含 `.git` 的目录作为项目打开 |
| 窗口提示没有配置远端 | 在仓库执行 `git remote add origin <gerrit-url>`，或添加后点窗口右上角“刷新” |
| 提示权限被拒绝 / 认证失败 | 在终端里执行同样的 `git push` 确认凭据（SSH Key、HTTPS 密码 / token、credential helper） |
| Gerrit 拒绝：`missing Change-Id` | 在仓库根目录执行提示中的 `commit-msg` 钩子安装命令，再 `git commit --amend --no-edit` 为已有提交补齐 Change-Id（多提交可用 `git rebase -i` 或重新生成） |
| `no new changes` | 提交内容与已有 Change 相同，未产生更新；修改提交后重试 |
| 刷新后目标分支列表为空 / 缺少分支 | 在终端 `git fetch <remote>` 后重试，或直接在目标分支输入框手填分支名 |

## License

MIT
