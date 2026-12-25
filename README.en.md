# Gerrit Push for OpenIDEA

[中文](README.md) | **English**

An OpenIDEA plugin that pushes commits on the current branch to Gerrit for review (`refs/for/<target branch>`). It provides a push window similar to the IntelliJ Gerrit plugin — assembles the ref, fills in reviewers / CCs / Topic / Hashtags / WIP, and shows the push result. It covers only the push window, not code review (Change lists, voting and comments stay on the Gerrit web page).

![Push window](docs/push-dialog.png)

![Push result](docs/push-result.png)

## Features

- **Push commits**: branch menu "Push to Gerrit…" / Tools / Find Action / `Ctrl+Alt+Shift+G`. The commit list selects the latest commit by default; "Push up to here" pushes only the selected commit and earlier ones. "Commit and Push Gerrit…" (`Ctrl+Alt+Shift+H`) above the commit message commits the checked files / blocks with `git commit` and pushes right away; if the commit succeeds but the push fails, "Continue push" retries without committing again.
- **Ref assembly**: the target branch defaults to the current branch, with `%r=…,cc=…,topic=…,hashtag=…,wip|ready` appended automatically; the `git push` command is previewed live and can be copied.
- **Change-Id**: each commit is checked and the hook install command is shown when missing; a HEAD without Change-Id gets a one-click "Amend HEAD to add Change-Id" (staged changes are untouched).
- **Amend and update patch set**: folds tracked worktree changes (optionally a checked subset; untracked files are never folded in) into HEAD, keeps the commit message and Change-Id, and pushes a new patch set to the original Change.
- **Precheck and closed Changes**: queries the server status of each Change-Id to push over SSH (new / new patch set / merged / abandoned / branch mismatch). Abandoned Changes are blocked before pushing; the handling page offers "Restore Change and continue push" or "Use a new Change-Id as a new Change". While a recovery is running both actions are locked with an elapsed-time progress line, and the bottom-right push button stays disabled (hover shows why) until the Change is resolved, so restore / re-create cannot be triggered twice. Precheck can be turned off in settings and degrades to local checks when SSH is unavailable.
- **Auto-fetch**: before the push window loads the commit list (on open / refresh) and before each precheck, runs `git fetch <remote> <target branch>` so the commit list and precheck results use the latest remote; on by default and can be turned off in settings, and a failed fetch only shows a notice without blocking the push.
- **Required review fields**: Reviewers / CCs / Topic / Hashtags can be marked required in settings; missing fields disable the button and are listed, and are checked again before pushing.
- **Feedback and notifications**: shows raw Git output and extracts Change links; common failures get Chinese / English hints; after a successful push an IDE notification opens or copies Change links in one click.
- **Status bar entry**: `Gerrit ⇡ N` shows how many commits the current branch is ahead of its remote (counted per project window); clicking opens the push window. Known non-Gerrit remotes (built-in public hosts such as GitHub / GitLab, or a remote whose SSH server explicitly answers as non-Gerrit) show `Gerrit ⚠` and pushing is blocked; `git ls-remote` can only prove a remote is Gerrit, so plain branches alone stay `Gerrit ?` and never block (a brand-new Gerrit project's first push looks exactly like that); a failed probe also shows `Gerrit ?` without blocking pushing; probes run under a total time budget, so an unreachable remote cannot stall the status bar; switching to a non-Gerrit remote in the window shows the blocked reason and never makes it the remembered default remote.
- **Preferences and language**: remembers repository / remote / reviewers / CCs / Topic / Hashtags / push status; the UI supports Chinese and English and follows the OpenIDEA UI language by default.
 - **Long pushes and executable approval**: the network push runs as a host background task (cancellable from the status bar progress) and is no longer bound by the single-call budget; opening the window and pushing / prechecking check the git / ssh executable approval state, offer a direct re-approve action in the window for an unapproved grant, and explain when the approved executable changed.

## Requirements

 - OpenIDEA 0.1.63+ (plugin API `^1.26`).
- A working local `git` with credentials to push to Gerrit (SSH key / credential helper); Gerrit must allow pushing to `refs/for/<branch>`.

## Installation

1. **Settings › Plugins** › gear › **Install Plugin from Package File…** and pick the Release asset `tyh97.gerrit-push-<version>.oiplugin`; or run `pwsh scripts/release.ps1`, then **Install Plugin from Disk…** and pick this folder.
2. Allow the permissions: `project.read`, `vcs.read`, `process:git`, `storage`, `events`, and optionally `clipboard`, `process:ssh`.

## Usage

1. Open the push window from the status bar `Gerrit`, the branch menu "Push to Gerrit…", or `Ctrl+Alt+Shift+G`.
2. Pick the repository (when there are several), remote and target branch (defaults to the current branch; can be typed); choose "Push up to here" in the commit list.
3. Fill in reviewers / CCs / Topic / Hashtags, choose WIP / Ready, and click **Push to Gerrit** (or `Ctrl+Enter`). On failure, **Back to edit** retries.

Reviewers / CCs accept email addresses or Gerrit usernames separated by commas, semicolons or spaces, deduplicated automatically, and map to `r=` / `cc=`. Example:

```text
git push origin HEAD:refs/for/feature-6.7%r=alice@example.com,r=bob,cc=carol@example.com,topic=driver/i42,wip
```

Unsafe characters in Topic / Hashtags are percent-encoded as UTF-8 `%XX`; the target branch may carry `refs/heads/` / `refs/for/` prefixes (stripped automatically).

### Settings

- **Language**: Auto (default; follows the OpenIDEA UI language: Chinese in Chinese environments, English otherwise), Chinese, English. The push window, notifications and status bar hints follow this setting, and an open dialog reloads after a change; the plugin listing and settings page are shown by the IDE in the UI language.
- **Required review fields**: checked fields are marked "Required" in the window, show a red border when empty and disable the button, and are checked again before pushing; Hashtags need at least one tag (a bare `#` does not count).
- **Pre-push precheck**: on by default; when off, server queries and closed-Change blocking are skipped (abandoned Changes can still be restored from the failure prompt).
- **Auto-fetch**: on by default; refreshes the target branch from the remote when the window opens or refreshes and before each precheck (at most once per target in a short window); when off, the locally known remote state is used, and failures only show a notice.

### Pin the entry to the left toolbar (optional)

Right-click the title bar › **Customize Main Toolbar** › select **VCS Widget** under Left › **Add…**, search `Gerrit` and add "Push to Gerrit…".

## Permissions

| Permission | Purpose |
| --- | --- |
| `project.read` / `vcs.read` | Locate the project root and Git repositories inside / around the project |
| `process:git` (high risk) | Run local git to read branches / commits and perform the push |
| `storage` | Remember form preferences |
| `events` | Refresh the status bar count after VCS changes; when denied, refresh only after opening the window / pushing |
| `clipboard` (optional) | Copy buttons and the notification's "Copy link" |
| `process:ssh` (optional) | Precheck queries and restoring abandoned Changes (`gerrit query` / `gerrit review --restore`) |

The plugin does not access the network directly and does not read or write project files; Git operations (including auto-fetch) run through the local git and precheck / restore through the local ssh, using system credentials.

Since plugin API 1.26 the plugin checks the `git` / `ssh` executable approval with `process.program_state` when the window opens and before pushing / prechecking: a missing grant (not-granted), a grant approved before the executable existed (not-approved) or an executable that changed after approval (changed) is shown at the top of the window; not-approved offers "Re-approve Git…" / "Re-approve SSH…" to ask the host for confirmation, while changed requires re-approving in **Settings › Plugins › Gerrit Push › Permissions**.

## Known limitations

- Change-Id requires the repository's `commit-msg` hook; without it Gerrit rejects the push and the window shows the install command.
- One-step commit and push bypasses IDE pre-commit checks and commit options (author / date / Sign-off / hook toggle); it always runs Git hooks and uses the system Git identity, and supports a single repository only.
- Amend and update patch set handles only HEAD and tracked files; it is unavailable for detached HEAD, in-progress merge / cherry-pick / rebase / revert, or when "Push up to here" is an older commit.
 - The network `git push` runs as a host background task (`tasks.begin-detached` + child polling), can exceed the 60-second single-call budget and can be cancelled from the status bar progress; closing the project window stops a running push. The local Git hook stage of commit / Amend still runs inside a single call budget (progress renews it; one extremely slow hook can still time out). The window is a modal dialog, so only one can be open at a time.
 - Auto-fetch and each SSH precheck / restore child have a timeout ceiling (20 s for fetch, 12 s per ssh call) and respect the remaining call budget; a timeout degrades to a notice / unavailable state instead of stalling the plugin instance.

## Development

```powershell
rustup target add wasm32-wasip2   # requires Rust
cargo test
pwsh scripts/release.ps1         # build wasm + package .oiplugin
```

- `scripts/release.ps1` only builds and packages: it never changes the version or commits; to release, update `plugin.toml`, `Cargo.toml` and `Cargo.lock` and rerun.
- With the `openidea-plugin` CLI installed, `openidea-plugin build / link / check` validates the manifest.
 - The SDK is vendored at `vendor/openidea-plugin` (`l0ng-ai/openidea` tag `v0.1.63`); replace it and sync `engines.openidea` when upgrading.
- The page and plugin exchange JSON messages with an `op` field; the protocol lives in `handle_message` in `src/lib.rs`. Message catalogs are in `i18n/` (backend) and `web/i18n-*.js` (frontend); manifest Chinese mappings are in `locales/`.

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| No Git repository found | Make sure the project is trusted and its root or a subdirectory is a Git repository |
| Permission / authentication failure | Run the same `git push` in a terminal to check credentials |
| `missing Change-Id` | Install the `commit-msg` hook, then `git commit --amend --no-edit` |
| `no new changes` | Content matches the existing Change; modify and retry |
| `change … closed` | Restore the Change or use a new Change-Id on the handling page; or Restore on the web page and re-precheck |
| Server precheck unavailable | Allow `process:ssh` and make sure ssh works and the remote is an SSH URL; pushing is not affected |
 | The window shows a Git / SSH approval notice | For an unapproved grant, click "Re-approve Git…" / "Re-approve SSH…" at the top of the window; when the executable changed, re-approve it in Settings › Plugins › Gerrit Push › Permissions; if process:git is not granted, allow it first |
| Footer "Required fields are empty" | Fill in the fields or uncheck them under Settings › Required review fields |
| Target branch list misses a branch | Run `git fetch <remote>` and retry, or type the branch name |

## License

MIT
