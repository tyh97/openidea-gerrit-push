(function () {
  "use strict";

  const $ = (id) => document.getElementById(id);

  const el = {
    repoPath: $("repoPath"),
    btnRefresh: $("btnRefresh"),
    loading: $("loading"),
    fatal: $("fatal"),
    fatalText: $("fatalText"),
    btnFatalRetry: $("btnFatalRetry"),
    main: $("main"),
    formView: $("formView"),
    resultView: $("resultView"),
    repoSelect: $("repoSelect"),
    repoSingle: $("repoSingle"),
    remoteSelect: $("remoteSelect"),
    targetInput: $("targetInput"),
    targetList: $("targetList"),
    refPreview: $("refPreview"),
    refError: $("refError"),
    btnCopyRef: $("btnCopyRef"),
    commitSummary: $("commitSummary"),
    commitsNotice: $("commitsNotice"),
    commitList: $("commitList"),
    commitsCard: $("commitsCard"),
    commitsTitle: $("commitsTitle"),
    pendingCard: $("pendingCard"),
    pendingSummary: $("pendingSummary"),
    pendingNotice: $("pendingNotice"),
    pendingMessage: $("pendingMessage"),
    pendingFiles: $("pendingFiles"),
    reviewers: $("reviewers"),
    cc: $("cc"),
    topic: $("topic"),
    hashtags: $("hashtags"),
    wip: $("wip"),
    reviewerChips: $("reviewerChips"),
    ccChips: $("ccChips"),
    commandPreview: $("commandPreview"),
    btnCopyCmd: $("btnCopyCmd"),
    statusText: $("statusText"),
    btnClose: $("btnClose"),
    btnPush: $("btnPush"),
    btnBack: $("btnBack"),
    resultIcon: $("resultIcon"),
    resultTitle: $("resultTitle"),
    resultSubtitle: $("resultSubtitle"),
    resultCommand: $("resultCommand"),
    resultLinksBlock: $("resultLinksBlock"),
    resultLinks: $("resultLinks"),
    resultOutput: $("resultOutput"),
    btnCopyResultCmd: $("btnCopyResultCmd"),
    btnCopyOutput: $("btnCopyOutput"),
    toast: $("toast"),
    branchPill: $("branchPill"),
  };

  const s = {
    sel: null,
    tip: "",
    allowMissing: false,
    preview: { destination: "", command: "", error: "" },
    previewPending: false,
    previewId: 0,
    refreshSeq: 0,
    activeRefreshId: -1,
    pushing: false,
    pushId: 0,
    result: null,
    loading: true,
    fatal: null,
    mode: "push",
    lastResultCommitted: false,
    amending: false,
    amendId: 0,
    amendResult: null,
    amendConfirm: false,
    amendPushing: false,
    amendSel: null,
  };

  let previewTimer = 0;
  let toastTimer = 0;

  // ---------------------------------------------------------------- helpers

  function send(obj) {
    try {
      if (window.openidea && typeof window.openidea.postMessage === "function") {
        window.openidea.postMessage(JSON.stringify(obj));
      }
    } catch (err) {
      // The frame may be detached while the dialog closes.
    }
  }

  function setText(node, text) {
    if (node) node.textContent = text == null ? "" : String(text);
  }

  function show(node, visible) {
    if (node) node.classList.toggle("hidden", !visible);
  }

  function shortHash(hash) {
    return hash ? String(hash).slice(0, 7) : "";
  }

  function parseTokens(input) {
    return String(input || "")
      .split(/[,;\uFF0C\uFF1B\s]+/)
      .map((t) => t.trim())
      .filter(Boolean);
  }

  function formatDate(iso) {
    if (!iso) return "";
    const d = new Date(iso);
    if (isNaN(d.getTime())) return iso;
    const pad = (n) => String(n).padStart(2, "0");
    return d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + " " + pad(d.getHours()) + ":" + pad(d.getMinutes());
  }

  function formatDuration(ms) {
    if (typeof ms !== "number" || ms < 0) return "";
    if (ms < 1000) return ms + " ms";
    return (ms / 1000).toFixed(1) + " s";
  }

  function normalizeTargetLabel(raw) {
    let t = String(raw || "").trim();
    if (t.indexOf("refs/for/") === 0) t = t.slice("refs/for/".length);
    else if (t.indexOf("refs/heads/") === 0) t = t.slice("refs/heads/".length);
    return t.replace(/^\/+|\/+$/g, "");
  }

  function applyTheme(theme) {
    if (!theme) return;
    const root = document.documentElement;
    if (typeof theme.dark === "boolean") root.dataset.theme = theme.dark ? "dark" : "light";
    const vars = theme.vars || {};
    for (const key of Object.keys(vars)) {
      try { root.style.setProperty(key, vars[key]); } catch (err) {}
    }
  }

  try {
    if (window.openidea && window.openidea.theme) applyTheme(window.openidea.theme);
    if (window.openidea && typeof window.openidea.onThemeChange === "function") {
      window.openidea.onThemeChange(applyTheme);
    }
  } catch (err) {}

  function setStatus(text, kind) {
    el.statusText.textContent = text || "";
    el.statusText.className = "status" + (kind ? " " + kind : "");
  }

  function toast(message) {
    el.toast.textContent = message;
    el.toast.classList.add("show");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => el.toast.classList.remove("show"), 1700);
  }

  let copySeq = 0;
  const copyWaiters = new Map();

  function copyText(text) {
    const value = text == null ? "" : String(text);
    if (!value || value === "—") {
      toast("没有可复制的内容");
      return;
    }
    // The page runs in a sandboxed frame the system clipboard rejects, so the
    // plugin performs the copy through the host's clipboard API.
    const id = ++copySeq;
    const timer = setTimeout(() => {
      if (copyWaiters.delete(id)) toast("复制超时，请手动选择文本复制");
    }, 2000);
    copyWaiters.set(id, timer);
    send({ op: "copy", id: id, text: value });
  }

  function onCopied(msg) {
    const timer = copyWaiters.get(msg.id);
    if (timer === undefined) return;
    clearTimeout(timer);
    copyWaiters.delete(msg.id);
    toast(
      msg.ok
        ? "已复制到剪贴板"
        : "复制失败：请在 Settings › Plugins 中允许 clipboard 权限，或手动选择文本复制"
    );
  }

  // ---------------------------------------------------------------- rendering

  function renderChips() {
    fillChips(el.reviewerChips, parseTokens(el.reviewers.value), "r");
    fillChips(el.ccChips, parseTokens(el.cc.value), "cc");
  }

  function fillChips(container, tokens, kind) {
    container.innerHTML = "";
    const seen = Object.create(null);
    for (const token of tokens) {
      const key = token.toLowerCase();
      if (seen[key]) continue;
      seen[key] = true;
      const chip = document.createElement("span");
      chip.className = "chip " + kind;
      chip.textContent = token;
      chip.title = token;
      container.appendChild(chip);
    }
    show(container, container.children.length > 0);
  }

  function includedIndex() {
    const commits = (s.sel && s.sel.commits) || [];
    return commits.findIndex((c) => c.hash === s.tip);
  }

  function includedCommits() {
    const commits = (s.sel && s.sel.commits) || [];
    const idx = includedIndex();
    if (idx < 0) return [];
    return commits.slice(idx);
  }

  // Commits a push would carry. When the list is truncated the hidden older
  // commits are pushed too, so the count is aheadCount minus the selected tip's
  // position — not just the visible suffix (selecting the 11th of 150 pushes 140).
  function includedCount() {
    const commits = (s.sel && s.sel.commits) || [];
    const total = (s.sel && s.sel.aheadCount) || commits.length;
    const truncated = !!(s.sel && s.sel.commitsTruncated);
    if (!truncated) return includedCommits().length;
    return total - Math.max(includedIndex(), 0);
  }

  function noticeNode(kind, text) {
    const node = document.createElement("div");
    node.className = "notice " + kind;
    const icon = document.createElement("span");
    icon.className = "notice-icon";
    icon.textContent = kind === "info" ? "i" : "!";
    const body = document.createElement("span");
    body.textContent = text;
    node.appendChild(icon);
    node.appendChild(body);
    return node;
  }

  function statusLabel(status) {
    const labels = {
      added: "新增",
      modified: "修改",
      deleted: "删除",
      renamed: "重命名",
      copied: "复制",
      "type-changed": "类型变更",
    };
    return labels[status] || status || "变更";
  }

  function renderPending() {
    const pending = s.sel && s.sel.pending;
    const commitMode = !!pending;
    s.mode = commitMode ? "commit" : "push";
    setText(el.commitsTitle, commitMode ? "未推送的提交（与本次提交一起推送）" : "提交");
    show(el.pendingCard, commitMode);
    const hasCommits = ((s.sel && s.sel.commits) || []).length > 0;
    show(el.commitsCard, !commitMode || hasCommits);
    if (!commitMode) return;
    el.pendingNotice.innerHTML = "";
    if (pending.warning) el.pendingNotice.appendChild(noticeNode("warn", pending.warning));
    setText(el.pendingSummary, (pending.amend ? "Amend · " : "") + (pending.fileCount || 0) + " 个文件");
    setText(el.pendingMessage, pending.message ? pending.message : "（提交信息为空）");
    el.pendingMessage.title = pending.message || "";
    el.pendingFiles.innerHTML = "";
    const files = pending.changes || [];
    if (!files.length) {
      const empty = document.createElement("div");
      empty.className = "empty-commits";
      empty.textContent = pending.amend ? "没有文件改动（仅修改提交信息 / Amend）" : "没有文件改动";
      el.pendingFiles.appendChild(empty);
    }
    for (const file of files) {
      const row = document.createElement("div");
      row.className = "pending-file";
      const badge = document.createElement("span");
      badge.className = "badge";
      badge.textContent = statusLabel(file.status);
      const code = document.createElement("code");
      code.textContent = file.oldPath && file.oldPath !== file.path ? file.oldPath + " → " + file.path : file.path;
      code.title = code.textContent;
      row.appendChild(badge);
      row.appendChild(code);
      el.pendingFiles.appendChild(row);
    }
  }

  function renderCommits() {
    const sel = s.sel || {};
    const commitMode = s.mode === "commit";
    const commits = sel.commits || [];
    el.commitList.innerHTML = "";
    el.commitsNotice.innerHTML = "";
    const oldPanel = el.commitsCard.querySelector(".amend-confirm");
    if (oldPanel) oldPanel.remove();
    if (s.amendConfirm && !canAmendPush()) {
      s.amendConfirm = false;
      s.amendSel = null;
    }

    if (!commits.length) {
      el.commitsNotice.appendChild(
        noticeNode(
          "info",
          commitMode
            ? "没有之前未推送的提交；本次提交后只推送本次新提交。"
            : "没有待推送的提交：当前分支相对于 " + (sel.remote || "origin") + "/" + (sel.target || "master") + " 没有领先提交。"
        )
      );
    }
    if (!sel.baseFound && commits.length) {
      el.commitsNotice.appendChild(
        noticeNode(
          "warn",
          "没有找到远端跟踪分支 " + sel.remote + "/" + sel.target + "，无法准确计算领先提交；下面列出当前分支最近 " + commits.length + " 个提交，请确认目标分支。"
        )
      );
    }
    if (sel.commitsTruncated && commits.length) {
      el.commitsNotice.appendChild(
        noticeNode(
          "warn",
          "当前分支相对 " +
            sel.remote +
            "/" +
            sel.target +
            " 领先 " +
            sel.aheadCount +
            " 个提交，列表只显示最新的 " +
            commits.length +
            " 个；推送时会连同更早的提交一起推送" +
            (commitMode ? "，列表之外更早的提交无法在这里检查 Change-Id。" : "。")
        )
      );
    }
    if (sel.branch === "HEAD") {
      el.commitsNotice.appendChild(noticeNode("warn", "当前处于分离头指针（detached HEAD）状态，将按所选提交的 SHA 推送。"));
    }
    if (sel.dirtyFiles > 0 && !commitMode) {
      // During amend confirmation the panel itself lists the worktree changes,
      // so the generic dirty warning is redundant (and misleading) there.
      if (!s.amendConfirm) {
        el.commitsNotice.appendChild(
          noticeNode("warn", "工作区有 " + sel.dirtyFiles + " 项未提交的改动，它们不会被推送；只会推送已提交的内容。")
        );
      }
      // Amend-and-push: fold the tracked worktree changes into HEAD and send
      // a new patch set of the same Change (message + Change-Id preserved).
      if (canAmendPush()) {
        const row = document.createElement("div");
        row.className = "amend-row";
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "btn";
        btn.textContent = s.amendConfirm ? "收起 Amend 确认" : "Amend 并更新补丁集…";
        btn.disabled = s.pushing;
        btn.title = "把工作区已跟踪文件的改动并入 HEAD（保留提交信息与 Change-Id），推送新补丁集更新原 Change";
        btn.addEventListener("click", () => {
          if (s.pushing) return;
          s.amendConfirm = !s.amendConfirm;
          const files = (s.sel && s.sel.worktree && s.sel.worktree.files) || [];
          s.amendSel = s.amendConfirm ? new Set(files.map((f) => f.path)) : null;
          renderCommits();
          updatePushEnabled();
        });
        row.appendChild(btn);
        if (s.pushing && s.amendPushing) {
          const busy = document.createElement("span");
          busy.className = "notice-sub";
          busy.textContent = "正在 Amend 并推送…";
          row.appendChild(busy);
        }
        el.commitsNotice.appendChild(row);
      }
    }

    // The panel is a card-level flex child (not part of the notices) so it
    // can shrink and scroll inside the card instead of overflowing it.
    if (s.amendConfirm) el.commitsCard.insertBefore(amendConfirmPanel(), el.commitList);
    // The panel replaces the commit list while confirming: HEAD is already
    // named in the panel title, and the freed height goes to the file list.
    show(el.commitList, !s.amendConfirm);

    const idx = includedIndex();
    const included = commitMode ? commits.slice() : includedCommits();
    const missing = included.filter((c) => !c.hasChangeId);

    if (missing.length) {
      const box = document.createElement("div");
      box.className = "notice warn";
      const icon = document.createElement("span");
      icon.className = "notice-icon";
      icon.textContent = "!";
      const body = document.createElement("div");
      body.className = "notice-body";
      const title = document.createElement("div");
      title.className = "notice-title";
      title.textContent = commitMode
        ? missing.length + " 个已有未推送提交缺少 Change-Id，按此推送时 Gerrit 通常会拒绝。"
        : missing.length + " 个将推送的提交缺少 Change-Id，Gerrit 通常会拒绝推送。";
      body.appendChild(title);
      // One-click fix for HEAD only: amend --no-edit lets the installed
      // commit-msg hook generate the Change-Id. Older commits need rebase.
      const head = commits[0];
      const headIncluded = commitMode || !s.tip || (head && s.tip === head.hash);
      if (head && !head.hasChangeId && headIncluded && sel.branch !== "HEAD") {
        const row = document.createElement("div");
        row.className = "amend-row";
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "btn";
        btn.textContent = "Amend HEAD 补 Change-Id";
        btn.disabled = s.amending;
        btn.title = "git commit --amend --no-edit：由已安装的 commit-msg 钩子为 HEAD 生成 Change-Id；用 HEAD 播种的临时索引提交，暂存区改动不受影响；只修复最新提交";
        btn.addEventListener("click", () => {
          if (s.amending) return;
          s.amending = true;
          s.amendResult = null;
          s.amendId += 1;
          send({ op: "amend-head", id: s.amendId, repo: sel.repo });
          renderCommits();
        });
        row.appendChild(btn);
        if (s.amending) {
          const busy = document.createElement("span");
          busy.className = "notice-sub";
          busy.textContent = "正在 amend…";
          row.appendChild(busy);
        }
        body.appendChild(row);
        if (s.amendResult) {
          const r = document.createElement("div");
          r.className = "notice-sub " + (s.amendResult.ok ? "amend-ok" : "amend-err");
          r.textContent = s.amendResult.message || "";
          body.appendChild(r);
          if (s.amendResult.output) {
            const pre = document.createElement("pre");
            pre.className = "amend-output";
            pre.textContent = s.amendResult.output;
            body.appendChild(pre);
          }
        }
      }
      if (sel.hookHint) {
        const sub = document.createElement("div");
        sub.className = "notice-sub";
        sub.textContent = "安装 commit-msg 钩子（在仓库根目录执行）：";
        body.appendChild(sub);
        const code = document.createElement("code");
        code.className = "inline-code";
        code.textContent = sel.hookHint;
        body.appendChild(code);
        const sub2 = document.createElement("div");
        sub2.className = "notice-sub";
        sub2.textContent = "安装后执行 git commit --amend --no-edit，为已有提交补齐 Change-Id。";
        body.appendChild(sub2);
      }
      const ack = document.createElement("label");
      ack.className = "ack";
      const cb = document.createElement("input");
      cb.type = "checkbox";
      cb.checked = s.allowMissing;
      cb.addEventListener("change", () => {
        s.allowMissing = cb.checked;
        updatePushEnabled();
      });
      const ackText = document.createElement("span");
      ackText.textContent = "我已了解风险，仍然推送缺少 Change-Id 的提交";
      ack.appendChild(cb);
      ack.appendChild(ackText);
      body.appendChild(ack);
      box.appendChild(icon);
      box.appendChild(body);
      el.commitsNotice.appendChild(box);
    }

    if (commits.length) {
      const aheadTotal = sel.aheadCount || commits.length;
      let summary = commitMode
        ? "已有 " + aheadTotal + " 个未推送提交"
        : "将推送 " +
          (sel.commitsTruncated ? includedCount() : included.length) +
          " / " +
          (sel.commitsTruncated ? aheadTotal : commits.length) +
          " 个提交";
      if (missing.length) summary += " · " + missing.length + " 个缺少 Change-Id";
      setText(el.commitSummary, summary);
    } else {
      setText(el.commitSummary, "");
    }

    commits.forEach((commit, i) => {
      const row = document.createElement("label");
      const isIncluded = commitMode || (idx >= 0 && i >= idx);
      row.className = "commit " + (isIncluded ? "included" : "excluded");
      row.title = commit.hash;

      const radio = document.createElement("input");
      radio.type = "radio";
      radio.name = "push-tip";
      radio.value = commit.hash;
      radio.checked = commit.hash === s.tip;
      radio.disabled = commitMode;
      radio.addEventListener("change", () => {
        if (!radio.checked) return;
        s.tip = commit.hash;
        s.allowMissing = false;
        renderCommits();
        requestPreview();
        updatePushEnabled();
      });

      const main = document.createElement("div");
      main.className = "commit-main";
      const subject = document.createElement("div");
      subject.className = "commit-subject";
      subject.textContent = commit.subject || "(无提交信息)";
      const meta = document.createElement("div");
      meta.className = "commit-meta";
      meta.textContent = shortHash(commit.hash) + " · " + (commit.author || "") + " · " + formatDate(commit.date);
      meta.title = commit.hash + (commit.email ? " · " + commit.email : "");
      main.appendChild(subject);
      main.appendChild(meta);

      const badges = document.createElement("div");
      badges.className = "commit-badges";
      if (i === idx && !commitMode) {
        const tipBadge = document.createElement("span");
        tipBadge.className = "badge tip";
        tipBadge.textContent = "推送至此";
        badges.appendChild(tipBadge);
      }
      const cid = document.createElement("span");
      cid.className = "badge " + (commit.hasChangeId ? "ok" : "missing");
      cid.textContent = commit.hasChangeId ? "Change-Id ✓" : "缺少 Change-Id";
      badges.appendChild(cid);

      row.appendChild(radio);
      row.appendChild(main);
      row.appendChild(badges);
      el.commitList.appendChild(row);
    });
  }

  function canAmendPush() {
    const sel = s.sel || {};
    if (s.mode === "commit" || sel.pushBlocked || sel.fatal || s.fatal || s.loading) return false;
    const wt = sel.worktree;
    if (!wt || !wt.total) return false;
    const head = (sel.commits || [])[0];
    if (!head || !head.hasChangeId) return false;
    if (sel.branch === "HEAD") return false;
    // Amending rewrites HEAD: an older selected tip would push more than agreed.
    if (s.tip && s.tip !== head.hash) return false;
    return true;
  }

  function amendConfirmPanel() {
    const sel = s.sel || {};
    const wt = sel.worktree || { files: [], total: 0, untracked: 0, truncated: false };
    const head = (sel.commits || [])[0] || {};
    const files = wt.files || [];
    if (!s.amendSel) s.amendSel = new Set(files.map((f) => f.path));
    const selected = s.amendSel;
    const panel = document.createElement("div");
    panel.className = "amend-confirm";
    const title = document.createElement("div");
    title.className = "notice-title";
    const dest = s.preview.destination || "refs/for/" + normalizeTargetLabel(el.targetInput.value);
    const tail = "（" + shortHash(head.hash) + " " + (head.subject || "") +
      "），保留提交信息与 Change-Id，然后推送到 " + (sel.remote || "origin") + " · " + dest + "。";
    panel.appendChild(title);
    const sub = document.createElement("div");
    sub.className = "notice-sub";
    sub.textContent = "勾选要并入的文件（含已暂存改动），未勾选的保留在工作区；推送更新原 Change 的补丁集。";
    panel.appendChild(sub);
    const selectRow = document.createElement("div");
    selectRow.className = "amend-select-row";
    const allWrap = document.createElement("label");
    allWrap.className = "amend-select-all";
    const all = document.createElement("input");
    all.type = "checkbox";
    const allText = document.createElement("span");
    allText.textContent = "全选";
    allWrap.appendChild(all);
    allWrap.appendChild(allText);
    const count = document.createElement("span");
    count.className = "amend-select-count";
    selectRow.appendChild(allWrap);
    selectRow.appendChild(count);
    panel.appendChild(selectRow);
    const list = document.createElement("div");
    list.className = "amend-confirm-files";
    const rows = [];
    const boxes = [];
    for (const file of files) {
      const row = document.createElement("label");
      row.className = "pending-file amend-file";
      const cb = document.createElement("input");
      cb.type = "checkbox";
      cb.checked = selected.has(file.path);
      cb.addEventListener("change", () => {
        if (cb.checked) selected.add(file.path);
        else selected.delete(file.path);
        row.classList.toggle("unchecked", !cb.checked);
        sync();
      });
      const badge = document.createElement("span");
      badge.className = "badge";
      badge.textContent = statusLabel(file.status);
      const code = document.createElement("code");
      code.textContent = file.oldPath && file.oldPath !== file.path ? file.oldPath + " → " + file.path : file.path;
      code.title = code.textContent;
      row.appendChild(cb);
      row.appendChild(badge);
      row.appendChild(code);
      row.classList.toggle("unchecked", !cb.checked);
      rows.push(row);
      boxes.push(cb);
      list.appendChild(row);
    }
    panel.appendChild(list);
    if (wt.truncated) {
      const tr = document.createElement("div");
      tr.className = "notice-sub";
      tr.textContent = "文件较多，仅列出前 " + files.length + " 个（共 " + wt.total + " 个）；勾选与全选只作用于列出的文件，未列出的不会并入。";
      panel.appendChild(tr);
    }
    const actions = document.createElement("div");
    actions.className = "amend-confirm-actions";
    const ok = document.createElement("button");
    ok.type = "button";
    ok.className = "btn primary";
    ok.textContent = "确认 Amend 并推送";
    ok.addEventListener("click", doAmendPush);
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.className = "btn";
    cancel.textContent = "取消";
    cancel.disabled = s.pushing;
    cancel.addEventListener("click", () => {
      s.amendConfirm = false;
      s.amendSel = null;
      renderCommits();
      updatePushEnabled();
    });
    actions.appendChild(ok);
    actions.appendChild(cancel);
    panel.appendChild(actions);
    // In-place refresh keeps the file list's scroll position while checking.
    function sync() {
      title.textContent = "将把 " + selected.size + " 个文件的改动并入 HEAD" + tail;
      count.textContent = "已选 " + selected.size + " / " + files.length + " 个文件";
      all.checked = files.length > 0 && selected.size === files.length;
      all.indeterminate = selected.size > 0 && selected.size < files.length;
      ok.disabled = s.pushing || selected.size === 0;
      ok.title = selected.size === 0 ? "请至少勾选一个要并入的文件" : "";
    }
    all.addEventListener("change", () => {
      selected.clear();
      if (all.checked) for (const f of files) selected.add(f.path);
      for (let i = 0; i < boxes.length; i++) {
        boxes[i].checked = all.checked;
        rows[i].classList.toggle("unchecked", !all.checked);
      }
      sync();
    });
    sync();
    return panel;
  }

  function doAmendPush() {
    if (s.pushing || !canAmendPush()) return;
    const files = (s.sel && s.sel.worktree && s.sel.worktree.files) || [];
    const selected = s.amendSel || new Set(files.map((f) => f.path));
    const paths = files.filter((f) => selected.has(f.path)).map((f) => f.path);
    if (!paths.length) return;
    s.pushing = true;
    s.amendPushing = true;
    s.amendConfirm = false;
    s.amendSel = null;
    s.pushId += 1;
    renderCommits();
    updatePushEnabled();
    const form = collectForm();
    form.amendPaths = paths;
    send({ op: "amend-push", id: s.pushId, form: form });
  }

  function updatePreviewUI() {
    const p = s.preview;
    if (p.error) {
      setText(el.refPreview, "—");
      el.refError.textContent = p.error;
      show(el.refError, true);
    } else if (p.destination) {
      setText(el.refPreview, p.destination);
      el.refError.textContent = "";
      show(el.refError, false);
    } else {
      setText(el.refPreview, "—");
      el.refError.textContent = "";
      show(el.refError, false);
    }
    setText(el.commandPreview, p.command || "—");
  }

  function collectForm() {
    return {
      repo: s.sel && s.sel.repo ? s.sel.repo : "",
      remote: s.sel ? s.sel.remote : "",
      target: el.targetInput.value,
      tip: s.mode === "commit" ? null : s.tip || null,
      reviewers: el.reviewers.value,
      cc: el.cc.value,
      topic: el.topic.value,
      hashtags: el.hashtags.value,
      wip: el.wip.value,
    };
  }

  function updatePushEnabled() {
    const commitMode = s.mode === "commit";
    const pending = s.sel && s.sel.pending;
    let disabled = false;
    if (s.pushing || s.amendConfirm) {
      disabled = true;
    } else if (!s.sel || s.sel.fatal || s.fatal) {
      disabled = true;
    } else if (s.loading) {
      disabled = true;
    } else if (s.sel.pushBlocked) {
      disabled = true;
    } else if (!el.targetInput.value.trim()) {
      disabled = true;
    } else if (s.previewPending || !s.preview.destination || s.preview.error) {
      disabled = true;
    } else if (commitMode) {
      if (!pending || pending.warning) disabled = true;
      else if (!pending.message || !pending.message.trim()) {
        if (!pending.amend) disabled = true;
      }
      if (pending && !(pending.changes || []).length && !pending.amend) disabled = true;
      const previous = s.sel.commits || [];
      if (previous.some((c) => !c.hasChangeId) && !s.allowMissing) disabled = true;
    } else {
      const inc = includedCommits();
      if (!inc.length) disabled = true;
      else if (inc.some((c) => !c.hasChangeId) && !s.allowMissing) disabled = true;
    }
    el.btnPush.disabled = disabled;
    el.btnPush.classList.toggle("busy", s.pushing);
    if (s.pushing) el.btnPush.textContent = s.amendPushing ? "Amend 并推送中…" : commitMode ? "提交并推送中…" : "推送中…";
    else el.btnPush.textContent = commitMode ? "提交并推送 Gerrit" : "推送到 Gerrit";

    if (s.fatal || !s.sel) return;
    if (s.pushing) {
      setStatus(s.amendPushing ? "正在 Amend 并推送到 Gerrit，请稍候…" : commitMode ? "正在提交并推送到 Gerrit，请稍候…" : "正在推送到 Gerrit，请稍候…", "");
    } else if (s.loading) {
      setStatus("正在读取仓库信息…", "");
    } else if (s.amendConfirm) {
      setStatus("请勾选要并入 HEAD 的文件并核对清单，确认后推送新补丁集", "");
    } else if (s.sel.pushBlocked) {
      setStatus(s.sel.pushBlocked, "error");
    } else if (commitMode && pending && pending.warning) {
      setStatus(pending.warning, "error");
    } else if (s.preview.error) {
      setStatus(s.preview.error, "error");
    } else if (!el.targetInput.value.trim()) {
      setStatus("请填写目标分支", "error");
    } else if (commitMode) {
      const previous = s.sel.commits || [];
      const missing = previous.filter((c) => !c.hasChangeId);
      const count = pending ? pending.fileCount || 0 : 0;
      const together = previous.length ? "，并连同 " + previous.length + " 个已有未推送提交" : "";
      if (missing.length && !s.allowMissing) {
        setStatus("请先勾选确认已有未推送提交缺少 Change-Id", "error");
      } else if (s.previewPending) {
        setStatus(
          "将先提交 " + count + " 个文件" + together + " 一起推送到 " + s.sel.remote + " · refs/for/" + normalizeTargetLabel(el.targetInput.value),
          ""
        );
      } else if (s.preview.destination) {
        setStatus("将先提交 " + count + " 个文件" + together + " 一起推送到 " + s.sel.remote + " · " + s.preview.destination, "");
      } else {
        setStatus("", "");
      }
    } else if (!(s.sel.commits || []).length) {
      setStatus("没有可推送的提交", "");
    } else {
      const inc = includedCommits();
      const missing = inc.filter((c) => !c.hasChangeId);
      if (missing.length && !s.allowMissing) {
        setStatus("请先勾选确认缺少 Change-Id 的提交", "error");
      } else if (s.previewPending) {
        setStatus("将推送 " + includedCount() + " 个提交到 " + s.sel.remote + " · refs/for/" + normalizeTargetLabel(el.targetInput.value), "");
      } else if (s.preview.destination) {
        setStatus("将推送 " + includedCount() + " 个提交到 " + s.sel.remote + " · " + s.preview.destination, "");
      } else {
        setStatus("", "");
      }
    }
  }

  function renderAll() {
    renderChips();
    renderPending();
    renderCommits();
    updatePreviewUI();
    updatePushEnabled();
  }

  function requestPreview() {
    if (!s.sel || s.sel.fatal || s.fatal) return;
    s.previewPending = true;
    updatePushEnabled();
    clearTimeout(previewTimer);
    previewTimer = setTimeout(sendPreview, 110);
  }

  function sendPreview() {
    if (!s.sel || s.sel.fatal || s.fatal) {
      s.previewPending = false;
      return;
    }
    const id = ++s.previewId;
    send({ op: "preview", id: id, form: collectForm() });
  }

  function onPreview(msg) {
    if (msg.id !== s.previewId) return;
    s.previewPending = false;
    s.preview = {
      destination: msg.destination || "",
      command: msg.command || "",
      error: msg.error || "",
    };
    // Keep an open amend confirmation in sync with the edited target/reviewers.
    if (s.amendConfirm) renderCommits();
    updatePreviewUI();
    updatePushEnabled();
  }

  // ---------------------------------------------------------------- state flow

  function showFatal(message, projectRoot) {
    s.fatal = message || "未知错误";
    s.loading = false;
    show(el.loading, false);
    show(el.main, false);
    show(el.fatal, true);
    setText(el.fatalText, message || "未知错误");
    setText(el.repoPath, projectRoot || "");
    el.repoPath.title = projectRoot || "";
    el.btnRefresh.classList.remove("busy");
    el.btnRefresh.disabled = false;
    el.btnPush.disabled = true;
    show(el.btnBack, false);
    el.btnClose.textContent = "关闭";
    setStatus("", "");
  }

  function reload() {
    s.loading = true;
    s.fatal = null;
    s.pushing = false;
    s.result = null;
    s.lastResultCommitted = false;
    s.amending = false;
    s.amendResult = null;
    s.amendConfirm = false;
    s.amendSel = null;
    s.amendPushing = false;
    s.amendId += 1;
    // Invalidate any refresh still in flight so its state cannot replace init.
    s.activeRefreshId = -1;
    document.body.classList.remove("result-mode");
    show(el.resultView, false);
    show(el.formView, true);
    show(el.loading, true);
    show(el.fatal, false);
    show(el.main, false);
    show(el.btnBack, false);
    el.btnBack.textContent = "返回修改";
    show(el.btnPush, true);
    el.btnClose.textContent = "取消";
    el.btnRefresh.disabled = true;
    el.btnRefresh.classList.add("busy");
    setStatus("正在读取仓库信息…", "");
    send({ op: "ready" });
  }

  function onState(msg) {
    const st = msg.state || {};
    if (msg.reason === "refresh") {
      if (typeof msg.id !== "number" || msg.id !== s.activeRefreshId) return;
      s.activeRefreshId = -1;
    }
    s.loading = false;
    s.sel = st;
    s.fatal = st.fatal || null;
    const commitMode = !!st.pending;
    s.mode = commitMode ? "commit" : "push";
    el.btnRefresh.disabled = false;
    el.btnRefresh.classList.remove("busy");

    if (st.fatal) {
      showFatal(st.fatal, st.projectRoot);
      return;
    }

    if (msg.reason === "init") {
      document.body.classList.remove("result-mode");
      show(el.resultView, false);
      show(el.formView, true);
      show(el.btnBack, false);
      el.btnBack.textContent = "返回修改";
      show(el.btnPush, true);
      el.btnClose.textContent = "取消";
      const form = st.form || {};
      el.reviewers.value = form.reviewers || "";
      el.cc.value = form.cc || "";
      el.topic.value = form.topic || "";
      el.hashtags.value = form.hashtags || "";
      el.wip.value = form.wip || "default";
    }

    const repos = st.repos || [];
    el.repoSelect.innerHTML = "";
    for (const repo of repos) {
      const option = document.createElement("option");
      option.value = repo;
      option.textContent = repo;
      el.repoSelect.appendChild(option);
    }
    if (repos.length > 1) {
      show(el.repoSelect, true);
      show(el.repoSingle, false);
      el.repoSelect.value = st.repo;
      el.repoSelect.disabled = commitMode;
    } else {
      show(el.repoSelect, false);
      show(el.repoSingle, true);
      setText(el.repoSingle, st.repo || "");
    }

    const remotes = st.remotes || [];
    el.remoteSelect.innerHTML = "";
    for (const remote of remotes) {
      const option = document.createElement("option");
      option.value = remote.name;
      const url = remote.pushUrl || remote.fetchUrl || "";
      option.textContent = remote.name + (url ? "  ·  " + url : "");
      option.title = url;
      el.remoteSelect.appendChild(option);
    }
    el.remoteSelect.value = st.remote || "";
    el.remoteSelect.disabled = remotes.length <= 1;

    el.targetList.innerHTML = "";
    for (const branch of st.branches || []) {
      const option = document.createElement("option");
      option.value = branch;
      el.targetList.appendChild(option);
    }
    el.targetInput.value = st.target || "";

    setText(el.repoPath, st.repo || st.projectRoot || "");
    el.repoPath.title = st.projectRoot || "";
    setText(el.branchPill, st.branch === "HEAD" ? "detached HEAD" : "分支 " + (st.branch || ""));

    const commits = st.commits || [];
    s.tip = commits.length ? commits[0].hash : "";
    s.allowMissing = false;
    s.amending = false;
    s.amendResult = null;
    s.amendConfirm = false;
    s.amendSel = null;
    s.amendPushing = false;
    s.preview = { destination: "", command: "", error: "" };
    s.previewPending = true;

    show(el.loading, false);
    show(el.fatal, false);
    show(el.main, true);

    renderAll();
    requestPreview();
  }

  function refreshState(selection) {
    if (!s.sel || s.sel.fatal || s.fatal) {
      reload();
      return;
    }
    if (document.body.classList.contains("result-mode")) {
      document.body.classList.remove("result-mode");
      show(el.resultView, false);
      show(el.formView, true);
      show(el.btnBack, false);
      show(el.btnPush, true);
      el.btnClose.textContent = "取消";
    }
    const id = ++s.refreshSeq;
    s.activeRefreshId = id;
    s.loading = true;
    s.previewPending = true;
    s.preview = { destination: "", command: "", error: "" };
    el.btnRefresh.disabled = true;
    el.btnRefresh.classList.add("busy");
    updatePreviewUI();
    updatePushEnabled();
    send({ op: "refresh", id: id, repo: selection.repo, remote: selection.remote, target: selection.target });
  }

  function onAmendResult(msg) {
    if (msg.id !== s.amendId) return;
    s.amending = false;
    s.amendResult = msg;
    if (msg.ok) {
      toast(msg.message || "已 amend HEAD，Change-Id 已补齐");
      // HEAD changed: re-read the commit list so badges and the preview follow.
      refreshState({
        repo: s.sel ? s.sel.repo : "",
        remote: s.sel ? s.sel.remote : "",
        target: el.targetInput.value.trim(),
      });
    } else {
      renderCommits();
    }
  }

  // ---------------------------------------------------------------- push

  function doPush() {
    if (s.pushing || !s.sel || el.btnPush.disabled) return;
    s.pushing = true;
    s.pushId += 1;
    updatePushEnabled();
    send({ op: s.mode === "commit" ? "commit-push" : "push", id: s.pushId, form: collectForm() });
  }

  function showResult(msg) {
    s.result = msg;
    s.lastResultCommitted = !!msg.committed;
    document.body.classList.add("result-mode");
    show(el.formView, false);
    show(el.resultView, true);
    show(el.btnBack, msg.committed ? !msg.ok : true);
    el.btnBack.textContent = msg.committed && !msg.ok ? "继续推送" : "返回修改";
    show(el.btnPush, false);
    el.btnClose.textContent = "关闭";
    el.resultView.classList.toggle("fail", !msg.ok);
    el.resultIcon.textContent = msg.ok ? "✓" : "✕";
    el.resultTitle.textContent = msg.ok
      ? (msg.amended ? "Amend 并推送成功" : msg.committed ? "提交并推送成功" : "推送成功")
      : (msg.amended
          ? (msg.committed ? "已 Amend，推送失败" : "Amend 失败")
          : (msg.committed ? "已提交，推送失败" : s.mode === "commit" ? "提交失败" : "推送失败"));
    const duration = formatDuration(msg.durationMs);
    el.resultSubtitle.textContent = msg.ok
      ? (msg.summary || "推送完成") + (duration ? " · 用时 " + duration : "")
      : (msg.error || "推送失败");
    setText(el.resultCommand, msg.command || "—");
    el.resultOutput.textContent = msg.output || (msg.ok ? "（git 没有输出）" : "（没有更多输出）");
    el.resultLinks.innerHTML = "";
    const links = msg.links || [];
    show(el.resultLinksBlock, links.length > 0);
    for (const url of links) {
      const row = document.createElement("div");
      row.className = "link-row";
      const code = document.createElement("code");
      code.textContent = url;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "link-btn";
      btn.textContent = "复制";
      btn.addEventListener("click", () => copyText(url));
      row.appendChild(code);
      row.appendChild(btn);
      el.resultLinks.appendChild(row);
    }
    setStatus(
      msg.ok ? (msg.amended ? "Amend 并推送成功" : msg.committed ? "提交并推送成功" : "推送成功") : (msg.error || "推送失败"),
      msg.ok ? "ok" : "error"
    );
    el.resultView.scrollTop = 0;
  }

  function onPushResult(msg) {
    if (msg.id !== s.pushId) return;
    s.pushing = false;
    s.amendPushing = false;
    showResult(msg);
  }

  function backToForm() {
    if (s.lastResultCommitted) {
      s.lastResultCommitted = false;
      reload();
      return;
    }
    document.body.classList.remove("result-mode");
    show(el.resultView, false);
    show(el.formView, true);
    show(el.btnBack, false);
    el.btnBack.textContent = "返回修改";
    show(el.btnPush, true);
    el.btnClose.textContent = "取消";
    requestPreview();
    updatePushEnabled();
  }

  function closeDialog() {
    try {
      if (window.openidea && window.openidea.dialog && typeof window.openidea.dialog.close === "function") {
        window.openidea.dialog.close();
        return;
      }
    } catch (err) {}
    try { window.close(); } catch (err) {}
  }

  // ---------------------------------------------------------------- events

  el.reviewers.addEventListener("input", () => {
    renderChips();
    requestPreview();
  });
  el.cc.addEventListener("input", () => {
    renderChips();
    requestPreview();
  });
  el.topic.addEventListener("input", requestPreview);
  el.hashtags.addEventListener("input", requestPreview);
  el.wip.addEventListener("change", requestPreview);

  el.targetInput.addEventListener("input", () => {
    if (s.sel) s.sel.target = normalizeTargetLabel(el.targetInput.value);
    requestPreview();
  });
  el.targetInput.addEventListener("change", () => {
    if (!s.sel || s.sel.fatal) return;
    refreshState({
      repo: s.sel.repo,
      remote: s.sel.remote,
      target: el.targetInput.value.trim(),
    });
  });

  el.repoSelect.addEventListener("change", () => {
    if (!s.sel) return;
    refreshState({ repo: el.repoSelect.value, remote: "", target: "" });
  });
  el.remoteSelect.addEventListener("change", () => {
    if (!s.sel) return;
    refreshState({
      repo: s.sel.repo,
      remote: el.remoteSelect.value,
      target: el.targetInput.value.trim(),
    });
  });

  el.btnRefresh.addEventListener("click", () => {
    if (!s.sel || s.sel.fatal || s.fatal) {
      reload();
      return;
    }
    refreshState({
      repo: s.sel.repo,
      remote: s.sel.remote,
      target: el.targetInput.value.trim(),
    });
  });
  el.btnFatalRetry.addEventListener("click", reload);
  el.btnPush.addEventListener("click", doPush);
  el.btnBack.addEventListener("click", backToForm);
  el.btnClose.addEventListener("click", closeDialog);

  el.btnCopyRef.addEventListener("click", () => copyText(s.preview.destination || el.refPreview.textContent));
  el.btnCopyCmd.addEventListener("click", () => copyText(s.preview.command || el.commandPreview.textContent));
  el.btnCopyResultCmd.addEventListener("click", () => copyText(s.result ? s.result.command : el.resultCommand.textContent));
  el.btnCopyOutput.addEventListener("click", () => copyText(s.result ? s.result.output : el.resultOutput.textContent));

  document.addEventListener("keydown", (event) => {
    if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
      if (document.body.classList.contains("result-mode")) return;
      event.preventDefault();
      doPush();
    }
  });

  // ---------------------------------------------------------------- messages

  function onMessage(text) {
    let msg;
    try {
      msg = JSON.parse(text);
    } catch (err) {
      return;
    }
    if (!msg || typeof msg !== "object") return;
    switch (msg.op) {
      case "state":
        onState(msg);
        break;
      case "preview":
        onPreview(msg);
        break;
      case "push-result":
        onPushResult(msg);
        break;
      case "copied":
        onCopied(msg);
        break;
      case "amend-result":
        onAmendResult(msg);
        break;
      case "reload":
        reload();
        break;
      default:
        break;
    }
  }

  try {
    if (window.openidea && typeof window.openidea.onMessage === "function") {
      window.openidea.onMessage(onMessage);
    }
  } catch (err) {}

  // Start: tell the plugin that the page is ready and ask for repository state.
  send({ op: "ready" });
})();
