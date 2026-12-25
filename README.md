# Gerrit Push for OpenIDEA

**中文** | [English](README.en.md)

一个 OpenIDEA 插件：把当前分支的提交推到 Gerrit 评审（`refs/for/<目标分支>`），提供类似 IDEA Gerrit 插件的推送窗口——自动组装 ref、填写审核人 / 抄送人 / Topic / Hashtags / WIP，并展示推送结果。只做推送窗口，不含代码评审界面（Change 列表、打分、评论仍在 Gerrit 网页）。

![推送窗口](docs/push-dialog.png)

![推送结果](docs/push-result.png)

## 功能

- **推送提交**：分支菜单「推送到 Gerrit…」/ Tools / Find Action / `Ctrl+Alt+Shift+G`；列表默认选中最新提交，可选「推送至此」只推所选提交及更早提交。提交窗口消息上方的「提交并推送 Gerrit…」（`Ctrl+Alt+Shift+H`）可按勾选的文件 / 代码块执行 `git commit` 后直接推送；提交成功但推送失败可「继续推送」。
- **组装 ref**：目标分支默认跟随当前分支，自动附带 `%r=…,cc=…,topic=…,hashtag=…,wip|ready`，实时预览 `git push` 命令并可复制。
- **Change-Id**：逐条检查并提示钩子安装命令；HEAD 缺少 Change-Id 时可一键「Amend HEAD 补 Change-Id」（不影响暂存区改动）。
- **Amend 并更新补丁集**：把工作区已跟踪改动（可部分勾选，未跟踪新文件不并入）并入 HEAD，保留提交信息与 Change-Id，推送新补丁集更新原 Change。
- **预检与已关闭 Change**：经 SSH 查询待推送 Change 的状态（新建 / 更新补丁集 / 已合并 / 已废弃 / 分支不符）；已废弃 Change 在推送前拦截，处理页提供「恢复 Change 并继续推送」或「换新 Change-Id，提交为新 Change」；处理进行中两个按钮锁定并显示已等待时长，Change 未处理完时右下角推送按钮保持禁用（悬停可看原因），避免重复触发恢复 / 换新。设置中可关闭预检，SSH 不可用时自动降级为本地检查。
- **自动 fetch**：打开 / 刷新推送窗口时与每次预检前自动 `git fetch <远端> <目标分支>`，提交列表与预检基于最新远端；默认开启，可在设置关闭，fetch 失败只显示提示、不阻止推送。
- **评审必填项**：可在设置中把审核人 / 抄送人 / Topic / Hashtags 设为必填；缺项时按钮禁用并列出缺项，推送前再校验。
- **反馈与通知**：展示 Git 原始输出并提取 Change 链接；常见失败给出中文 / 英文提示；成功后 IDE 通知可一键打开 / 复制 Change 链接。
- **状态栏入口**：`Gerrit ⇡ N` 显示当前分支领先远端的提交数（多个项目窗口各自统计），点击打开推送窗口；已知非 Gerrit 远端（内置的 GitHub / GitLab 等公网域名，或 SSH 明确回答非 Gerrit 的远端）显示 `Gerrit ⚠` 并禁推；`git ls-remote` 只能证明远端是 Gerrit——只见普通分支时保持 `Gerrit ?` 而不阻断（新建的 Gerrit 项目首次推送就是这种情况）；探测失败同样显示 `Gerrit ?` 且不阻断推送；探测有总时长预算，不可达的远端不会拖住状态栏；在窗口里切到非 Gerrit 远端会显示禁推原因且不会把它记成默认远端。
- **偏好与语言**：记住仓库 / 远端 / 审核人 / 抄送人 / Topic / Hashtags / 推送状态；界面支持中 / 英文，默认跟随 OpenIDEA 界面语言。
 - **长推送与可执行文件授权**：网络推送运行在宿主后台任务中（可在状态栏进度处取消），不再受单次调用预算限制；打开窗口和推送 / 预检前会检查 git / ssh 的可执行文件授权状态，授权未确认时可在窗口顶部直接重新授权，可执行文件在授权后变化时给出明确提示。

## 环境要求

 - OpenIDEA 0.1.63+（插件 API `^1.26`）。
- 本机 `git` 可用且具备推送 Gerrit 的凭据（SSH Key / credential helper）；Gerrit 允许 `refs/for/<branch>` 推送。

## 安装

1. **Settings › Plugins** › 齿轮 › **Install Plugin from Package File…** 选 Release 附件 `tyh97.gerrit-push-<version>.oiplugin`；或运行 `pwsh scripts/release.ps1` 构建后 **Install Plugin from Disk…** 选本文件夹。
2. 权限弹窗允许 `project.read`、`vcs.read`、`process:git`、`storage`、`events`，可选 `clipboard`、`process:ssh`。

## 使用

1. 打开推送窗口：状态栏 `Gerrit`、分支菜单「推送到 Gerrit…」或 `Ctrl+Alt+Shift+G`。
2. 选仓库（多仓库时）/ 远端 / 目标分支（默认当前分支，可手填）；在提交列表选择「推送至此」。
3. 填审核人 / 抄送人 / Topic / Hashtags，选 WIP / Ready；点 **推送到 Gerrit**（或 `Ctrl+Enter`）。失败可 **返回修改** 重试。

审核人 / 抄送人支持邮箱或 Gerrit 用户名，逗号 / 分号 / 空格分隔、自动去重，分别写入 `r=` / `cc=`。示例：

```text
git push origin HEAD:refs/for/feature-6.7%r=alice@example.com,r=bob,cc=carol@example.com,topic=driver/i42,wip
```

Topic / Hashtags 的不安全字符按 UTF-8 做 `%XX` 转义；目标分支可带 `refs/heads/` / `refs/for/` 前缀（自动去掉）。

### 设置项

- **界面语言**：自动（默认，跟随 OpenIDEA 界面语言：中文环境显示中文，其余显示英文）、中文、English。推送窗口、通知与状态栏提示按该设置显示，切换后已打开窗口会重新载入；插件描述与设置页由 IDE 按界面语言显示。
- **评审必填项**：勾中的字段在窗口标「必填」，空着时红框提示、按钮禁用，推送前再校验；Hashtags 需至少一个标签（纯 `#` 不算）。
- **推送前预检**：默认开启；关闭后跳过服务端查询与已关闭 Change 拦截（已废弃 Change 仍可在推送失败后从提示入口恢复）。
- **自动 fetch**：默认开启；打开 / 刷新窗口和每次预检前自动拉取目标分支的最新远端状态，同目标短时间内只拉一次；关闭后只用本地已知的远端状态，失败仅提示。

### 把入口固定到工具栏左侧（可选）

右键标题栏 › **Customize Main Toolbar** › Left 选 **VCS Widget** › **Add…** 搜 `Gerrit` 加入「推送到 Gerrit…」。

## 权限说明

| 权限 | 用途 |
| --- | --- |
| `project.read` / `vcs.read` | 定位项目根与项目内 / 外层 Git 仓库 |
| `process:git`（高风险） | 调用本机 git 读分支 / 提交并执行 push |
| `storage` | 记住表单偏好 |
| `events` | VCS 变化后刷新状态栏计数；拒绝后仅开窗口 / 推送后刷新 |
| `clipboard`（可选） | 复制按钮与通知「复制链接」 |
| `process:ssh`（可选） | 预检查询与恢复废弃 Change（`gerrit query` / `gerrit review --restore`） |

插件不直接访问网络、不读写项目文件；Git 操作（含自动 fetch）走本机 git，预检 / 恢复走本机 ssh，凭据沿用系统配置。

插件 API 1.26 起会在打开窗口与推送 / 预检前用 `process.program_state` 检查 `git` / `ssh` 的可执行文件授权：未授权（not-granted）、授权时未找到可执行文件（not-approved）或可执行文件在授权后变化（changed）时，窗口顶部会显示原因；not-approved 可直接点「重新授权 Git…」/「重新授权 SSH…」调用宿主确认，changed 需要到 **Settings › Plugins › Gerrit Push › Permissions** 重新授权。

## 已知限制

- Change-Id 依赖仓库的 `commit-msg` 钩子；未安装时推送会被 Gerrit 拒绝，窗口给出安装命令。
- 一步提交并推送不经过 IDE 提交前检查与提交选项（作者 / 日期 / Sign-off / 钩子开关），始终运行 Git 钩子、用系统 Git 身份；仅支持单仓库。
- Amend 并更新补丁集只处理 HEAD 与已跟踪文件；detached HEAD、merge / cherry-pick / rebase / revert 进行中、「推送至此」选在更早提交时不提供。
 - 网络 `git push` 在宿主后台任务（`tasks.begin-detached` + 子进程轮询）中执行，可超过单次调用的 60 秒预算，可在状态栏进度处取消；关闭项目窗口会终止正在进行的推送。提交 / Amend 的本地 Git 钩子阶段仍在单次调用预算内（进度会续期，单个钩子极慢时仍可能超时）。窗口为模态对话框，不能同时开多个。
 - 自动 fetch 与每次 SSH 预检 / 恢复子进程有超时上限（fetch 20 秒、单次 ssh 12 秒），并受当前调用剩余时间预算约束；超时会降级为提示 / 不可用，不会拖垮插件实例。

## 开发

```powershell
rustup target add wasm32-wasip2   # 需要 Rust
cargo test
pwsh scripts/release.ps1         # 构建 wasm + 打包 .oiplugin
```

- `scripts/release.ps1` 只构建与打包，不改版本号、不自动提交；升版本需同步 `plugin.toml`、`Cargo.toml` 与 `Cargo.lock` 后重跑。
- 装有 `openidea-plugin` CLI 时可用 `openidea-plugin build / link / check` 校验清单。
 - SDK vendored 于 `vendor/openidea-plugin`（`l0ng-ai/openidea` 标签 `v0.1.63`）；升级时替换并同步 `engines.openidea`。
- 页面与插件通过带 `op` 的 JSON 消息通信，协议见 `src/lib.rs` 的 `handle_message`；文案目录在 `i18n/`（后端）与 `web/i18n-*.js`（前端），清单中文映射在 `locales/`。

## 故障排查

| 现象 | 处理 |
| --- | --- |
| 未找到 Git 仓库 | 确认项目已信任且根目录或子目录是 Git 仓库 |
| 权限 / 认证失败 | 终端执行同样的 `git push` 核对凭据 |
| `missing Change-Id` | 装 `commit-msg` 钩子后 `git commit --amend --no-edit` 补齐 |
| `no new changes` | 内容与已有 Change 相同，修改后重试 |
| `change … closed` | 处理页恢复 Change 或换新 Change-Id；也可网页 Restore 后重新预检 |
| 服务端预检不可用 | 允许 `process:ssh` 并确认 ssh 可用、远端为 SSH 地址；不影响推送 |
 | 窗口顶部提示 Git / SSH 授权未确认或已变化 | 授权未确认（授权时未找到可执行文件）时点顶部「重新授权 Git…」/「重新授权 SSH…」；提示可执行文件已变化时到 设置 › 插件 › Gerrit Push › 权限 重新授权；process:git 未授权则先允许该权限 |
| 页脚「必填项未填写」 | 补齐字段，或在设置 › 评审必填项 取消勾选 |
| 目标分支列表缺分支 | `git fetch <remote>` 后重试，或手填分支名 |

## License

MIT
