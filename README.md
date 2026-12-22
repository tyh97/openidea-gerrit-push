# Gerrit Push for OpenIDEA

一个 OpenIDEA 插件：把当前分支的提交直接推到 Gerrit 评审（`refs/for/<目标分支>`），提供类似 IDEA Gerrit 插件的**代码推送窗口**——自动组装 ref、填写审核人 / 抄送人 / Topic / Hashtags / WIP，并展示推送结果。

只包含推送窗口的主要功能；Code Review 界面（Change 列表、打分、评论、提交队列）仍请使用 Gerrit 网页。

![推送窗口](docs/push-dialog.png)

![推送结果](docs/push-result.png)

## 功能

- **一步提交并推送（0.2.0+）**：在提交工具窗口 / 提交对话框的消息上方工具栏点「提交并推送 Gerrit…」，确认弹窗里的待提交改动与提交信息后，先执行 `git commit`（运行 Git 钩子，Gerrit 的 `commit-msg` 钩子会生成 Change-Id），再连同当前分支已有但未推送的提交一起推送到 `refs/for/<当前分支>`。支持只勾选部分文件 / 部分代码块与 Amend（含仅改提交信息）。
- **Amend 并更新补丁集**：评审打回后，在推送窗口点「Amend 并更新补丁集…」，确认面板列出工作区已跟踪文件的改动（含已暂存），默认全选、可只勾选部分文件并入 HEAD，保留提交信息与 Change-Id，随后推送新补丁集更新原 Change；未勾选的改动保留在工作区，未跟踪的新文件不会并入。
- **Dry-run 预检**：推送窗口打开后自动通过 SSH 查询每个待推送 Change-Id 在 Gerrit 上的状态，逐条标注「新建 Change / 更新补丁集 / 已是最新补丁集 / 已合并 / 已废弃 / 分支不符」；发现已废弃 Change 时不再在表单内弹面板：点击「推送到 Gerrit」进入二级处理页，提供「恢复 Change 并继续推送」「换新 Change-Id，提交为新 Change」「重新预检」与再次推送；重新预检通过后处理页直接放行推送，避免服务端状态变化后数据不同步。恢复后若本地提交已是该 Change 的当前补丁集，直接提示「已恢复、无需推送」，不执行必然被 no new changes 拒收的重复推送；预检范围内全部为「已是最新补丁集」时推送按钮禁用并说明原因。已合并进目标分支的提交标绿「已合并」，推送时由 Gerrit 自动跳过；在它分支合并或已废弃的按「分支不符」提示。同一 Change-Id 因 cherry-pick 可能在多个分支各有一个 Change：预检优先取目标分支上的那个判定（更新补丁集 / 已废弃等）；仅当目标分支上还没有、而其它分支有时才标「分支不符」（推送会在目标分支新建 Change，不影响其它分支上的 Change）；悬停预检行或对应徽标可查看解释。设置 › 插件 › Gerrit Push 提供「推送前预检」开关（默认开启）：关闭后跳过服务端预检查询与 Amend 前的 closed 拦截，直接推送以加快速度；已废弃 Change 仍会在推送失败后给出恢复 / 换新入口，显式点「恢复 Change 并…」仍会执行恢复；开关变化经 settings-changed 立即同步到已打开的推送窗口，无需重开。需要可选的 `process:ssh` 权限；拒绝或 SSH 不可用时降级为仅本地检查，推送流程不受影响。设置变更后 45 秒内为宿主 git 子进程冷启动惩罚窗口（实测首个子进程 20-40s）：开窗复用上次状态缓存即时响应、状态栏暂停自动刷新并在窗口结束后补一次真实刷新，避免阻塞单线程实例导致状态栏点击排队；显式刷新/推送不受限制；预检的服务端查询同样暂停，窗口结束后自动重跑。
- **已关闭 Change 一键处理**：原 Change 被废弃（Abandoned）时，可选「恢复 Change 并继续推送」（`gerrit review --restore` 恢复并确认重新打开后继续原流程）或「换新 Change-Id，提交为新 Change」（amend 去掉旧 Change-Id，由 commit-msg 钩子生成新值后推送，创建全新 Change）；已合并（Merged）的 Change 只提供换新 Change-Id。Amend 并更新补丁集在 amend 前先做该检查，推送失败提示 Change 已关闭时结果页同样给出这两个入口。
- **自动组装 `refs/for/…`**：默认目标分支**跟随当前分支**（当前在 `feature-6.7` 时生成 `refs/for/feature-6.7`，在 `master` 时生成 `refs/for/master`），可手动修改；detached HEAD 时回退到 `master`。自动附带 `%r=…,cc=…,topic=…,hashtag=…,wip|ready` 等 Gerrit push options。
- **提交列表**：按 `<remote>/<目标分支>..HEAD` 列出待推送提交（最多 100 个）；可按“推送到哪个提交”只推前面一部分（所选提交及其更早提交）。预检计数与徽标只跟随实际将推送的范围：把「推送至此」选到更早提交而排除 HEAD 时，HEAD 的已废弃提示与计数随之消失；提交徽标（推送至此 / Change-Id / 预检结论）排在提交第二行横向展示，一行提交只占两行高度；表单不再内嵌恢复面板（移到二级处理页），空间不足时提交卡片整体滚动兜底，弹窗较矮时左列整体滚动而不是把列表压成一条。
- **Change-Id 检查**：逐条标注是否带 `Change-Id` 页脚；缺少时给出 `commit-msg` 钩子安装命令，并要求勾选确认才允许继续推送。
- **审核人 / 抄送人**：审核人写入 `r=`，抄送人写入 `cc=`，支持邮箱或 Gerrit 用户名，逗号 / 分号 / 空格分隔，自动去重。
- **Topic / Hashtags / WIP / Ready**：可选，自动做 ref 安全字符转义。
- **推送前预览**：实时显示组装后的 ref 与完整 `git push` 命令，可一键复制。
- **推送反馈**：展示 `git push` 原始输出；提取 Change 链接；对常见失败（缺少 Change-Id、no new changes、认证失败、Change 已关闭、非快进等）给出中文原因提示。被预检 / 守卫拦截而未执行 `git push` 时，结果页显示「推送命令（未执行）」与计划命令、以及「原因（未执行 git push）」拦截说明，不再留下空的命令 / 输出框。
- **推送完成通知**：推送成功后弹出 IDE 通知，带「打开 Change」「复制链接」按钮，关闭弹窗后也能一键在浏览器打开评审页面；一次推送多个 Change 时可打开全部（最多 10 个，超出部分提示在弹窗内复制）或复制全部链接。失败不弹通知，原因与原始输出仍在弹窗内。
- **Amend HEAD 补 Change-Id**：将推送的提交缺少 Change-Id 且缺的是最新提交（HEAD）时，警告框内提供「Amend HEAD 补 Change-Id」按钮：一键执行 `git commit --amend --no-edit`，由已安装的 `commit-msg` 钩子生成 Change-Id，随后自动刷新提交列表。暂存区已有改动也不受影响：amend 通过从 HEAD 播种的私有临时索引提交（与一步提交同一机制），只重写 HEAD 的提交信息，真实暂存区与工作区保持原样；要求非 detached HEAD、无进行中的 merge/cherry-pick/rebase（按 `git status` 的真实操作状态判断，历史 rebase 残留的 `REBASE_HEAD` 引用不会误拦）；未装钩子或 HEAD 已带 Change-Id 时拒绝执行并说明原因。只修复 HEAD，更早的提交仍需 `git rebase -i` 配合钩子补齐。
- **记住偏好**：上次的仓库、远端、审核人、抄送人、Topic、Hashtags、推送状态保存在插件本机存储中（目标分支每次按当前分支带出）。
- **工作区提醒**：有未提交改动或 detached HEAD 时给出提示。
- **状态栏常驻入口**：状态栏显示 `Gerrit ⇡ N` —— 当前分支领先 `<远端>/<分支>` 的提交数（含已推送待合入），点击直接打开推送窗口；提交、切换分支、fetch 后自动刷新（需 `events` 权限，拒绝后只在打开窗口或推送后刷新）。没有领先提交显示 `Gerrit ✓`；远端分支本地不存在（新分支或未 fetch）显示 `Gerrit ⇡ ?`。同时开多个项目窗口时互不串用：未初始化的窗口显示中性项（纯 Gerrit，不显示计数）；当前窗口在安装后的第一次焦点/光标信号（通常是关闭安装/权限弹窗、焦点回到编辑器时）初始化自己的计数，切换到其他窗口时该窗口再检测并显示自己的计数；初始化完成后光标移动不再触发刷新，刷新只由编辑器焦点、打开/保存文件、磁盘文件变更与 VCS 事件驱动；已初始化窗口另有每 120 秒静默兜底刷新（窗口关闭即停止；刷新只读本机 git，不联网、不显示进度条）。宿主没有窗口焦点事件，激活瞬间无法定位焦点窗口，故当前窗口的初始化落在第一次焦点信号上。多仓库项目只统计默认仓库（上次使用或第一个发现的），可在推送窗口切换。
- **非 Gerrit 远端识别**：远端是 GitHub / GitLab / Gitee / Bitbucket 等已知非 Gerrit 服务时，状态栏显示 `Gerrit ⚠`，推送窗口给出原因并禁用推送按钮（服务端同样拒绝）；请改用 IDE 原生推送。自建主机无法仅凭地址判断时仍按 Gerrit 尝试推送；SSH 29418 端口、gerrit/review 主机名、`/gerrit/` 路径或名为 `gerrit` 的远端会被识别为 Gerrit。

## 环境要求

- OpenIDEA 0.1.62 或更新版本（插件 API `^1.25`；窗口使用 `contributes.dialogs`，页面通过 `window.openidea` 与插件通信）。
- 本机可执行 `git`（插件通过 `process:git` 调用系统 git），且本机 git 已具备推送 Gerrit 的凭据（SSH Key / credential helper）。
- 目标仓库的 Gerrit 允许通过 `refs/for/<branch>` 推送评审；推送账户需要有对应权限。

## 安装

安装包经 GitHub Releases 分发（`dist/` 构建产物不提交进仓库）：

1. 打开 **Settings › Plugins**。
2. 齿轮菜单 › **Install Plugin from Package File…** 选择 Release 附件 `tyh97.gerrit-push-<version>.oiplugin`；或从源码安装：先 `pwsh scripts/release.ps1` 构建，再 **Install Plugin from Disk…** 选择 `openidea-gerrit-push` 文件夹（含 `plugin.toml` 与 `dist/plugin.wasm`）。
3. 在权限弹窗中允许：`project.read`、`vcs.read`、`process:git`、`storage`、`events`，以及可选的 `clipboard`（复制按钮使用）。
4. 若通过 `openidea-plugin link` 链接开发，则把本文件夹加入 `links.json` 后在 **Settings › Plugins** 中 **Review Permissions…** 允许即可。

## 使用

打开一个已信任的项目后，有两个命令：

### 一步提交并推送（推荐）

在 **提交工具窗口**（非模态提交界面）或 **提交对话框** 里，消息输入框上方的工具栏会有一个插件图标按钮（悬停提示 **提交并推送 Gerrit…**）——这是 OpenIDEA 官方提供的 `commit.message` 插件菜单入口。它也会出现在 **Tools › 提交并推送 Gerrit…**、Find Action（搜索 `提交并推送 Gerrit`）与快捷键 `Ctrl+Alt+Shift+H`（macOS 为 `Meta+Alt+Shift+H`）。

1. 在提交窗口勾选要提交的文件 / 代码块，写好提交信息（可选 Amend）。
2. 点消息上方工具栏的插件图标（或 `Ctrl+Alt+Shift+H`），弹出 Gerrit 弹窗：左侧显示待提交文件清单、提交信息，以及**当前分支已有但尚未推送的提交列表**（标题为「未推送的提交（与本次提交一起推送）」，带 Change-Id 标记）；右侧照常填写审核人、抄送人、Topic 等并选择远端 / 目标分支（默认当前分支）。
3. 点 **提交并推送 Gerrit**（或 `Ctrl+Enter`）：先按提交窗口里的勾选与提交信息执行 `git commit`，成功后立刻把新提交和列表里已有的未推送提交一起推到 `refs/for/<目标分支>`，结果页显示 Change 链接与 Git 输出。

补充说明：

- 提交由插件调用系统 `git commit` 完成（使用按提交窗口内容构造的临时索引）：支持部分文件勾选、部分代码块（按 `pending_commit` 给出的改动摘要）、新增 / 删除 / 重命名与 Amend；运行 Git 钩子（`pre-commit`、`commit-msg` 等），因此装好 Gerrit `commit-msg` 钩子时 Change-Id 会照常生成。
- **已有未推送的提交会一起推送并显示**：列表按 `<远端>/<目标分支>..HEAD` 计算（如 `origin/master..HEAD`），本次新提交 + 这些已有提交会一并推送；提交模式下这些已有提交只展示、不能单独取消（只想推其中一部分请走「推送到 Gerrit…」）；若其中缺少 Change-Id 会要求勾选确认。
- 如果提交成功但推送失败，结果页会明确显示「已提交，推送失败」并保留提交哈希；点 **继续推送** 会切回普通推送窗口，可调整后重试推送，不会重复提交。
- 一次只能提交并推送一个仓库的改动；提交窗口里跨多个仓库的勾选会提示改用原生提交后再推送。
- **不经过 IDE 的提交前检查与提交选项**：静态分析 / TODO 检查、插件 `commitChecks`，以及作者 / 日期 / Sign-off / “运行 Git 钩子”开关不会套用；请以 Git 身份配置（`user.name` / `user.email`）和 Git 钩子为准。提交成功后 IDE 提交窗口里的提交信息可能仍需手动清空。
- 这一步的入口由 OpenIDEA 插件 API 决定：原生「提交并推送…」按钮行与原生对话框**不能**由插件改写或在旁边加按钮，也没有可覆盖原生按钮/动作的 API；`commit.message` 是官方给提交窗口提供的插件入口。
- **为什么没有直接调用原生「提交」按钮**：OpenIDEA 的 IDE action 里没有“只提交不推送”的动作——`vcs.commit` 只负责打开提交窗口，`vcs.commitAndPush` 在原生提交后会继续走原生 push（弹原生推送窗或直接推 upstream），插件无法拦截或取消后续 push；API 1.25 也没有新增可覆盖按钮/对话框的接口。因此一步流程由插件自己执行 `git commit`；如果需要 IDE 的提交前检查，请先用原生「提交」再点「推送到 Gerrit…」。

### 推送已有提交

已经完成原生提交、只想推送时，用「推送到 Gerrit…」：

- **分支菜单（推荐）**：点击顶部工具栏的当前分支（如 `master`）打开分支弹窗，点 **推送到 Gerrit…** —— 它和原生的 **更新项目… / 提交… / 推送…** 在同一个菜单里（插件的 `git.branches.popup` 集成）；
- 菜单 **Tools › 推送到 Gerrit…**；
- Find Action（`Ctrl+Shift+A`）搜索 `Gerrit Push`；
- 快捷键 `Ctrl+Alt+Shift+G`（macOS 为 `Meta+Alt+Shift+G`，可在 Keymap 中修改）。

### Amend 并更新补丁集（评审打回后）

Change 已在 Gerrit 上、评审意见要求修改时，不必再走「改代码 → 暂存 → 原生 Amend 提交 → 推送」四步：

1. 在工作区改好代码（不需要手动暂存），打开「推送到 Gerrit…」窗口。
2. 「工作区有 N 项未提交的改动」提示下会出现 **Amend 并更新补丁集…** 按钮（条件：最新提交带 Change-Id、非 detached HEAD、「推送至此」选在最新提交）。点击后展开确认面板，列出已跟踪改动的文件清单与目标 ref；清单默认全选，可取消勾选只并入部分文件（未勾选的改动保留在工作区）。文件多时清单在面板内部滚动，确认/取消按钮始终可见，不会遮住窗口底部。
3. 点 **确认 Amend 并推送**：插件用 HEAD 播种的临时索引执行 `git commit --amend --no-edit`，只把勾选文件的改动（已暂存 + 未暂存）并入 HEAD，提交信息与 Change-Id 保持不变（Git 钩子照常运行），随后推送到 `refs/for/<目标分支>`——Gerrit 上是原 Change 的新补丁集，不会新建 Change。
4. 结果页显示「Amend 并推送成功」与 Change 链接； amend 成功但推送失败时显示「已 Amend，推送失败」，可点 **继续推送** 调整后重试，不会重复 amend。
5. 若 HEAD 的 Change-Id 对应的 Change 已关闭（已废弃 / 已合并），amend 前的预检会直接拦截并给出「恢复 Change 并更新补丁集」「换新 Change-Id，提交为新 Change」两个一键入口，不会先 amend 再被服务端拒绝。

说明与守卫：

- 未跟踪的新文件不会并入；需要提交新文件请用「提交并推送 Gerrit…」。
- 只并入勾选的路径（重命名/复制会连同旧路径一起处理）；一个都没勾时确认按钮不可用；勾选的文件若已不在工作区改动中（期间被还原或提交），会拒绝执行并提示刷新后重新勾选。文件超过 1000 个时只列出前 1000 个，勾选与全选只作用于列出的文件，未列出的不会并入。
- detached HEAD、merge / cherry-pick / rebase / revert 进行中、HEAD 没有 Change-Id、工作区没有已跟踪改动时拒绝执行并给出原因；HEAD 缺 Change-Id 时先用「Amend HEAD 补 Change-Id」。
- amend 后若提交信息的 Change-Id 丢失或变化（钩子非官方版本等），不会执行推送并明确报错，避免误建新 Change。
- 真实索引在 amend 后按并入的路径同步（`git reset -q HEAD -- <paths>`），工作区文件本身不被改动；同步失败会在结果中提示。
- 换新 Change-Id 同样走 HEAD 播种的临时索引：只去掉提交信息里的 `Change-Id:` 页脚（其余内容原样保留），由钩子生成新值；钩子未生成新值时不推送并明确报错。恢复 Change 走 Gerrit SSH 命令行（`gerrit review --restore`），恢复后会重新查询确认状态已重新打开才继续推送。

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
| `events` | 订阅 `vcs-changed` 事件：提交、切换分支、fetch 后自动刷新状态栏的未推送提交计数；拒绝后状态栏仍可用，但只在打开推送窗口或推送后刷新 |
| `clipboard`（可选） | 页面「复制」按钮与推送成功通知的「复制链接」按钮经插件调用宿主剪贴板 API 写入系统剪贴板；未授权或拒绝时提示手动选择文本复制（沙箱页面内不做兜底写入） |
| `process:ssh`（可选） | Dry-run 预检与一键恢复：调用本机 `ssh` 执行 Gerrit 命令行（`gerrit query` 查询 Change 状态、`gerrit review --restore` 恢复废弃 Change），沿用系统 git 的 SSH 凭据；拒绝后预检降级为仅本地检查，推送不受影响 |

插件不直接访问网络、不会读写项目文件；所有 Git 操作都由本机 `git` 完成，预检 / 恢复由本机 `ssh` 调用 Gerrit 命令行完成（可选权限），凭据沿用系统 git / SSH 配置。

## 已知限制

- **Change-Id 依赖 `commit-msg` 钩子**：「提交并推送 Gerrit」会用系统 `git commit` 执行仓库钩子，装了 Gerrit 的 `commit-msg` 钩子时自动生成 Change-Id；未安装则不生成，推送会因缺少 Change-Id 被拒绝。「推送到 Gerrit…」只检查并给出钩子安装提示；已有提交可在安装钩子后执行 `git commit --amend --no-edit` 补齐。
- **一步提交并推送不经过 IDE 的提交流程**：不会运行 IDE 的提交前检查（静态分析 / TODO / 插件 `commitChecks`），也不套用提交选项里的作者 / 日期 / Sign-off / “运行 Git 钩子”开关；提交使用系统 Git 身份（`user.name` / `user.email`），始终运行 Git 钩子。只支持单仓库提交；跨仓库改动请用原生提交后再推送。
- **Amend 并更新补丁集只处理 HEAD 与已跟踪文件**：只 amend 最新提交（更早的提交需要 rebase）；未跟踪新文件不并入；不经过 IDE 的提交前检查，Git 钩子照常运行；「推送至此」选在更早提交时不提供该按钮。
- **无法替换 / 内嵌原生「提交并推送…」**：OpenIDEA 插件 API 没有提交按钮行的贡献点，也不能覆盖原生动作或把 Gerrit 目标塞进原生「提交并推送…」对话框；本插件通过官方 `commit.message` 入口在提交窗口消息上方提供图标按钮，并自带弹窗完成提交 + 推送。
- **目标分支建议列表来自本地 remote-tracking refs**（如 `refs/remotes/origin/*`）；远端新分支未 `git fetch` 时可直接手动输入分支名。
- **单次推送约 60 秒上限**：插件在宿主 `task` 内执行 `git push`（宿主对带 task 的调用给 60 秒预算）；特别大的仓库或很慢的网络可能超时。
- **提交期间按文件续期**：一步提交时插件在临时索引里逐个文件构造改动块，并每次 `report` 一次进度来续期宿主的 60 秒预算；用户取消时会在 `git commit` 之前停止，不会留下半个提交。
- **提交窗口内容变化的二次校验有限**：宿主只在提交窗口自身的命令 / 事件里返回 `pending-commit`；本插件的提交请求来自推送对话框，拿不到草稿时就改为校验「仓库 HEAD 是否在窗口打开后发生变化」并据此拒绝提交。弹窗是模态的，正常情况下用户改不了提交窗口；但外部进程若只改工作区、不产生新提交，这类改动不会被拦截。
- **部分勾选如何落到提交里**：修改 / 重命名 / 复制 / 类型变更按宿主给出的改动块构造补丁，重命名与复制在没有文件头时会先把 HEAD 里的旧内容写进临时索引再应用改动块；若宿主给出的改动无法与 HEAD 对齐（例如旧路径不在 HEAD 中），会明确报错并提示改用原生提交，而不是把整个文件悄悄提交。新增 / 删除文件始终按整文件提交。
- **不提供 Review 功能**：查看 Change、打分、评论等请到 Gerrit 网页；结果页会列出推送输出中的 Change 链接，可复制后打开。
- **非 Gerrit 远端只识别已知公共主机**：GitHub/GitLab 等会被禁止推送；自建 GitLab 等与自建 Gerrit 无法仅凭 URL 区分，仍允许尝试推送（由 Gerrit 服务端拒绝）。
- 窗口是模态对话框，不能同时开多个；重新执行命令会让已打开的窗口刷新仓库状态。
- 项目根目录不是 Git 仓库时，依赖 IDE 的 VCS 仓库映射（`vcs.read`）找到子目录仓库；若 IDE 未识别，请在项目根目录执行一次 `git` 操作或直接用包含 `.git` 的目录作为项目打开。

## 开发

```text
openidea-gerrit-push/
├─ plugin.toml                 插件清单（id: tyh97.gerrit-push，API ^1.25）
├─ Cargo.toml
├─ src/lib.rs                  插件入口、对话框消息协议、状态构建、推送与结果处理
├─ src/gerrit.rs               refs/for 组装、参数校验、转义（纯逻辑 + 单测）
├─ src/git.rs                  git 调用、临时索引提交、输出解析（纯逻辑 + 单测）
├─ src/precheck.rs             Gerrit SSH 预检 / 恢复（URL 解析、查询解析、verdict 纯逻辑 + 单测）
├─ scripts/release.ps1         构建 wasm → 打包 .oiplugin（不改版本号、不自动提交）
├─ web/index.html              推送窗口页面
├─ web/app.js                  窗口交互（无构建工具、无外部依赖）
├─ web/styles.css              跟随 IDE 主题的样式
├─ vendor/openidea-plugin/     OpenIDEA Rust SDK v0.1.62（API 1.25，随仓库 vendored，含 WIT）
└─ dist/plugin.wasm            构建产物
```

### 构建与测试

```powershell
# 需要 Rust 与 wasm32-wasip2 目标
rustup target add wasm32-wasip2
cd openidea-gerrit-push
cargo test
# 构建 wasm、复制到 dist/plugin.wasm、打包 dist/tyh97.gerrit-push-<version>.oiplugin
pwsh scripts/release.ps1
```

- 本目录是一个独立的 Git 仓库（`git init` 于 `openidea-gerrit-push/`，与上层 `openIdea-plugins` 仓库相互独立）。
- 脚本只负责构建与打包：校验 `plugin.toml` 与 `Cargo.toml` 的 `version` 一致后构建 wasm、生成 `dist/tyh97.gerrit-push-<version>.oiplugin`，**不会修改版本号、也不会自动 git 提交**。升版本与发布提交由你手动掌握：同步改两处 `version` → 重跑 `pwsh scripts/release.ps1` → 需要时自行 `git add` / `git commit`。

仓库里 vendored 的 SDK 来自 `l0ng-ai/openidea` 标签 `v0.1.62`（`sdk/rust/openidea-plugin` 与 `wit/`），离线即可构建；升级时替换 `vendor/openidea-plugin` 并同步调整 `plugin.toml` 的 `engines.openidea`。

> 2026-12-21：内置 SDK 已升级到 `v0.1.62`（插件 API 1.25），功能不变；`cargo test` 29 项通过，`pwsh scripts/release.ps1` 打包 `dist/tyh97.gerrit-push-0.2.9.oiplugin`。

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
| 页面 → 插件 | `precheck` | Dry-run 预检：按表单仓库 / 远端 / 目标分支查询每个待推送 Change-Id 的服务端状态（SSH 不可用时降级） |
| 插件 → 页面 | `precheck-result` | `ok`、`server.available` / `server.reason`、`target`、`commits[]`（`hash`、`changeId`、`verdict`、`status`、`number`、`url` 等）；verdict：new / update / noop / merged / abandoned / branch-mismatch / no-change-id / unchecked |
| 插件 → 页面 | `closed-change` | 推送被拒 / amend 前拦截且确认 Change 已关闭时附带 `change`（number、status、url、changeId、branch、patchSet），页面据此给出一键恢复 / 换新 Change-Id 入口 |
| 插件 → 页面 | `push-result` | `ok`、`summary`、`error`、`output`、`links`、`exitCode`、`durationMs` 等 |
| 页面 → 插件 | `commit-push` | 一步提交并推送：按提交窗口 draft 执行 `git commit`，再 `git push` 到 Gerrit（`state.pending` 存在时可用） |
| 页面 → 插件 | `amend-head` | 一键 amend HEAD 补 Change-Id（`repo` 指定仓库；需已装 commit-msg 钩子；暂存区改动不受影响） |
| 插件 → 页面 | `amend-result` | `ok`、`message`、`output`、`oldHash`、`newHash`；成功后页面刷新提交列表，提交模式下同步更新 HEAD 守卫 |
| 页面 → 插件 | `amend-push` | Amend 并更新补丁集：把勾选的工作区已跟踪改动并入 HEAD（保留提交信息与 Change-Id），再 `git push` 到 Gerrit；`form.amendPaths` 为勾选路径清单（缺省并入全部已跟踪改动）；结果 `committed: true, amended: true` |
| 页面 → 插件 | `push` / `amend-push`（恢复模式） | `form.recover = "restore"`：先恢复废弃 Change 并确认重新打开，再走原推送 / amend 流程；`form.recover = "new-id"`：amend 换新 Change-Id 后推送为新 Change（amend-push 时仍并入 `amendPaths` 勾选改动） |
| 页面 → 插件 | `copy` | 把文本写入系统剪贴板（由插件调用宿主 `clipboard` 能力） |
| 插件 → 页面 | `copied` | 复制结果（`ok` / `error`），页面据此提示成功或“请允许 clipboard 权限” |
| 插件 → 页面 | `push-result`（提交模式） | 额外包含 `committed`、`commitHash`；提交成功但推送失败时 `committed: true, ok: false` |
| 插件 → 页面 | `reload` | 再次执行打开命令且窗口已打开时，通知页面刷新状态 |

## 故障排查

| 现象 | 处理 |
| --- | --- |
| 窗口提示“未在当前项目中找到 Git 仓库” | 确认项目已信任，且项目根目录或子目录是 Git 仓库；必要时把包含 `.git` 的目录作为项目打开 |
| 窗口提示没有配置远端 | 在仓库执行 `git remote add origin <gerrit-url>`，或添加后点窗口右上角“刷新” |
| 提示权限被拒绝 / 认证失败 | 在终端里执行同样的 `git push` 确认凭据（SSH Key、HTTPS 密码 / token、credential helper） |
| Gerrit 拒绝：`missing Change-Id` | 在仓库根目录执行提示中的 `commit-msg` 钩子安装命令，再 `git commit --amend --no-edit` 为已有提交补齐 Change-Id（多提交可用 `git rebase -i` 或重新生成） |
| `no new changes` | 提交内容与已有 Change 相同，未产生更新；修改提交后重试 |
| Gerrit 拒绝：`change … closed` | 原 Change 已废弃（或 amend 目标已合并）。预检开启时点击推送会进入二级处理页，给出「恢复 Change 并继续推送」「换新 Change-Id，提交为新 Change」「重新预检」入口；也可在 Gerrit 网页 Restore 后在处理页重新预检再推送 |
| 预检显示「服务端预检不可用」 | 在 Settings › Plugins 允许 `process:ssh`，并确认本机 `ssh` 可用、远端是 SSH 地址；不影响推送本身 |
| 刷新后目标分支列表为空 / 缺少分支 | 在终端 `git fetch <remote>` 后重试，或直接在目标分支输入框手填分支名 |

## License

MIT
