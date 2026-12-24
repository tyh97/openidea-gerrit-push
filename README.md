# Gerrit Push for OpenIDEA

一个 OpenIDEA 插件：把当前分支的提交推到 Gerrit 评审（`refs/for/<目标分支>`），提供类似 IDEA Gerrit 插件的**代码推送窗口**——自动组装 ref、填写审核人 / 抄送人 / Topic / Hashtags / WIP，并展示推送结果。只做推送窗口；Change 列表、打分、评论等 Review 功能仍用 Gerrit 网页。

![推送窗口](docs/push-dialog.png)

![推送结果](docs/push-result.png)

## 功能

- **一步提交并推送**：提交窗口 / 提交对话框消息上方工具栏的「提交并推送 Gerrit…」按钮（`Ctrl+Alt+Shift+H`）：按勾选的文件 / 代码块与提交信息执行 `git commit`（运行 Git 钩子生成 Change-Id），再连同当前分支已有未推送提交一起推送；提交成功但推送失败时可「继续推送」，不会重复提交。
- **推送已有提交**：分支菜单「推送到 Gerrit…」（与原生更新 / 提交 / 推送同菜单）、Tools、Find Action、`Ctrl+Alt+Shift+G`；提交列表可选「推送至此」只推所选提交及其更早提交。
- **Amend 并更新补丁集**：评审打回后把工作区已跟踪改动（含已暂存、可部分勾选）并入 HEAD，保留提交信息与 Change-Id 推送新补丁集；未跟踪新文件不并入。
- **Dry-run 预检与已关闭 Change 处理**：经 SSH 查询每个待推送 Change-Id 的服务端状态并逐条标注；已废弃 Change 在推送前拦截，处理页提供「恢复 Change 并继续推送」「换新 Change-Id，提交为新 Change」；设置 › 插件 可关闭预检（需可选 `process:ssh`，拒绝或不可用时降级为仅本地检查）。推送成功后点「返回修改」回到表单会自动重新预检一次（预检开启时）。
- **评审必填项校验**：设置 › 插件 › Gerrit Push 的「评审必填项」勾选列表把勾中字段设为必填；缺项时推送按钮禁用、页脚列出缺项，推送 / 提交并推送 / Amend 并更新补丁集在执行 git 前再校验一次；勾选变化即时同步到已打开窗口。
- **自动组装 ref**：目标分支默认跟随当前分支，自动附带 `%r=…,cc=…,topic=…,hashtag=…,wip|ready`；实时预览 ref 与完整 `git push` 命令，可一键复制。
- **Change-Id 检查**：逐条标注缺失并给出钩子安装命令；缺的是 HEAD 时可一键「Amend HEAD 补 Change-Id」（HEAD 播种临时索引，暂存区改动不受影响）。
- **推送反馈与通知**：展示 Git 原始输出、提取 Change 链接、常见失败给出可读原因（中 / 英文）；被拦截未执行 git 时结果页标明「未执行」；成功后 IDE 通知可一键打开 / 复制 Change 链接。
- **状态栏常驻入口**：`Gerrit ⇡ N` 显示当前分支领先远端的提交数，点击打开推送窗口，多项目窗口互不串用；GitHub / GitLab 等已知非 Gerrit 远端显示 `Gerrit ⚠` 并禁推。
- **记住偏好**：仓库、远端、审核人、抄送人、Topic、Hashtags、推送状态本机保存（目标分支每次按当前分支带出）。
- **中 / 英文界面**：设置 › 插件 › Gerrit Push › **界面语言** 可选「自动（跟随 OpenIDEA）/ 中文 / English」，默认自动：中文（`zh*`）显示中文，其余显示英文；推送窗口、通知、状态栏提示均按该设置显示（切换后已打开窗口会重新载入），插件清单 / 设置页 / 权限说明由 IDE 按 OpenIDEA 界面语言显示中英文。

## 环境要求

- OpenIDEA 0.1.62+（插件 API `^1.25`）。
- 本机 `git` 可用且已具备推送 Gerrit 的凭据（SSH Key / credential helper）；Gerrit 允许 `refs/for/<branch>` 推送。

## 安装

1. **Settings › Plugins** › 齿轮 › **Install Plugin from Package File…** 选 Release 附件 `tyh97.gerrit-push-<version>.oiplugin`；或源码安装：`pwsh scripts/release.ps1` 构建后 **Install Plugin from Disk…** 选本文件夹。
2. 权限弹窗允许 `project.read`、`vcs.read`、`process:git`、`storage`、`events`，可选 `clipboard`、`process:ssh`。

## 使用

1. **推送目标**：选仓库（多仓库时）、远端、目标分支（默认当前分支，可手填）。
2. **提交**：默认选中最新提交；点更早的提交则只推该提交及其之前提交；徽标标注 Change-Id 与预检结论。
3. **评审设置**：填审核人 / 抄送人 / Topic / Hashtags，选 WIP / Ready；必填字段空着时按钮禁用、页脚列缺项。
4. 点 **推送到 Gerrit**（或 `Ctrl+Enter`）；失败可 **返回修改** 重试。

审核人 / 抄送人支持邮箱或 Gerrit 用户名，逗号 / 分号 / 空格分隔、自动去重，分别写入 `r=` / `cc=`。ref 示例：

```text
git push origin HEAD:refs/for/feature-6.7%r=alice@example.com,r=bob,cc=carol@example.com,topic=driver/i42,wip
```

Topic / Hashtags 的不安全字符按 UTF-8 做 `%XX` 转义；目标分支可带 `refs/heads/` / `refs/for/` 前缀（自动去掉）。

### 界面语言

设置 › 插件 › Gerrit Push ›「界面语言」：**自动**（默认，跟随 OpenIDEA 界面语言：中文环境显示中文，其余显示英文）、**中文**、**English**。推送窗口、通知与状态栏提示按该设置显示；切换设置后已打开的推送窗口会自动重新载入。插件清单与设置页文字由 IDE 按 OpenIDEA 界面语言从包内 `locales/zh.json` / `locales/zh-CN.json` 选用，不随此设置变化。

### 评审必填项

设置 › 插件 › Gerrit Push ›「评审必填项」：审核人 / 抄送人 / Topic / Hashtags 四个复选框，默认都不勾。勾中的字段在推送窗口标「必填」（悬浮徽标看说明），空着时字段红框提示、推送禁用；后端在三条推送路径执行 git 前同样校验，缺项直接拦截并列出要补的字段。Hashtags 需至少一个标签（纯 `#` 不算）。

### 把入口固定到工具栏左侧（可选）

右键标题栏 › **Customize Main Toolbar** › Left 列表选中 **VCS Widget** › **Add…** 搜 `Gerrit` 加入「推送到 Gerrit…」；布局存全局设置，升级插件后仍有效。

## 权限说明

| 权限 | 用途 |
| --- | --- |
| `project.read` / `vcs.read` | 定位项目根与项目内 / 外层 Git 仓库 |
| `process:git`（高风险） | 调用本机 git 读分支 / 提交并执行 push |
| `storage` | 记住表单偏好 |
| `events` | VCS 变化后自动刷新状态栏计数；拒绝后仅开窗口 / 推送后刷新 |
| `clipboard`（可选） | 复制按钮与通知「复制链接」；拒绝时提示手动复制 |
| `process:ssh`（可选） | 预检查询与恢复废弃 Change（`gerrit query` / `gerrit review --restore`）；拒绝后预检降级 |

插件不直接访问网络、不读写项目文件；Git 操作走本机 git，预检 / 恢复走本机 ssh，凭据沿用系统配置。

## 已知限制

- Change-Id 依赖仓库的 `commit-msg` 钩子；未安装时推送会被 Gerrit 拒绝，窗口给出安装命令。
- 一步提交并推送不经过 IDE 提交前检查与提交选项（作者 / 日期 / Sign-off / 钩子开关），始终运行 Git 钩子、用系统 Git 身份；只支持单仓库，跨仓库请先原生提交再推送。
- Amend 并更新补丁集只处理 HEAD 与已跟踪文件；detached HEAD、merge / cherry-pick / rebase / revert 进行中、「推送至此」选在更早提交时不提供。
- 插件 API 无法替换或内嵌原生「提交并推送…」按钮 / 对话框，故自带弹窗完成提交 + 推送。
- 单次推送约 60 秒宿主预算上限；超大仓库 / 慢网络可能超时。
- 窗口为模态对话框，不能同时开多个；不含 Review 界面。

## 开发

```powershell
rustup target add wasm32-wasip2   # 需要 Rust
cargo test
pwsh scripts/release.ps1         # 构建 wasm + 打包 .oiplugin
```

- `scripts/release.ps1` 只构建与打包：**不改版本号、不自动提交**；升版本需同步 `plugin.toml`、`Cargo.toml` 与 `Cargo.lock` 后重跑，提交自行掌握。
- 装有 `openidea-plugin` CLI 时可用 `openidea-plugin build / link / check`（check 按 IDE 安装同款校验清单）。
- SDK vendored 于 `vendor/openidea-plugin`（`l0ng-ai/openidea` 标签 `v0.1.62`），离线可构建；升级时替换并同步 `engines.openidea`。
- 页面与插件经 `window.openidea.postMessage` / `host::post_view_message` 以带 `op` 的 JSON 消息通信，协议见 `src/lib.rs` 的 `handle_message`。
- 双语实现：`i18n/zh.json`、`i18n/en.json` 为后端文案目录（键 → 模板，编译时内嵌 WASM，代码用 `t!("key", 参数 = 值)` 调用）；`web/i18n-zh.js`、`web/i18n-en.js` 为推送窗口词典（键名与占位符风格同后端，两套词典独立维护，`web/i18n.js` 是引擎，按 state / settings-changed 的 `lang` 切换）；语言设置存于 `settings.schema.json` 的 `language`（`auto`/`zh`/`en`），`src/i18n.rs` 的 `current()` 每次读取它（`auto` 时再按 `host::locale()` 判断）；`locales/zh.json`、`locales/zh-CN.json` 把 `plugin.toml` 与 `settings.schema.json` 的英文原文映射为中文（由 IDE 按界面语言选用，随包发布）。

## 故障排查

| 现象 | 处理 |
| --- | --- |
| 未找到 Git 仓库 | 确认项目已信任且根目录或子目录是 Git 仓库 |
| 权限 / 认证失败 | 终端执行同样的 `git push` 核对凭据 |
| `missing Change-Id` | 装 `commit-msg` 钩子后 `git commit --amend --no-edit` 补齐 |
| `no new changes` | 内容与已有 Change 相同，修改后重试 |
| `change … closed` | 处理页恢复 Change 或换新 Change-Id；也可网页 Restore 后重新预检 |
| 服务端预检不可用 | 允许 `process:ssh` 并确认 ssh 可用、远端为 SSH 地址；不影响推送 |
| 页脚「必填项未填写」 | 补齐字段，或在设置 › 评审必填项 取消勾选 |
| 目标分支列表缺分支 | `git fetch <remote>` 后重试，或手填分支名 |

## License

MIT
