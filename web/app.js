(function () {
  "use strict";

  const I18N = window.I18N;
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
    commitsMeta: $("commitsMeta"),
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
    reqReviewers: $("reqReviewers"),
    reqCc: $("reqCc"),
    reqTopic: $("reqTopic"),
    reqHashtags: $("reqHashtags"),
    topicSub: $("topicSub"),
    hashtagsSub: $("hashtagsSub"),
    reviewersError: $("reviewersError"),
    ccError: $("ccError"),
    topicError: $("topicError"),
    hashtagsError: $("hashtagsError"),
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
    resultCmdLabel: $("resultCmdLabel"),
    resultLinksBlock: $("resultLinksBlock"),
    resultLinks: $("resultLinks"),
    resultOutput: $("resultOutput"),
    resultOutputLabel: $("resultOutputLabel"),
    btnCopyResultCmd: $("btnCopyResultCmd"),
    btnCopyOutput: $("btnCopyOutput"),
    toast: $("toast"),
    branchPill: $("branchPill"),
    programNotice: $("programNotice"),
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
    precheck: null,
    precheckRunning: false,
    precheckSeq: 0,
    closedChange: null,
    lastAmendPaths: null,
    lastPushOp: "push",
    intercept: false,
    programBusy: false,
    recoverBusy: null,
    recoverCtx: null,
  };

  let previewTimer = 0;
  let toastTimer = 0;
  let precheckTimer = 0;
  let recoverTimer = 0;

  const VERDICT_LABELS = {
    get new() { return I18N.t("new_change"); },
    get update() { return I18N.t("update_patch_set"); },
    get noop() { return I18N.t("up_date"); },
    get merged() { return I18N.t("merged"); },
    get abandoned() { return I18N.t("abandoned"); },
    get "branch-mismatch"() { return I18N.t("branch_mismatch"); },
  };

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

  function joinList(items) {
    return items.join(I18N.t("list_separator"));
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
      toast(I18N.t("nothing_copy"));
      return;
    }
    // The page runs in a sandboxed frame the system clipboard rejects, so the
    // plugin performs the copy through the host's clipboard API.
    const id = ++copySeq;
    const timer = setTimeout(() => {
      if (copyWaiters.delete(id)) toast(I18N.t("copy_timed_out_select_text_copy_manually"));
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
        ? I18N.t("copied_clipboard")
        : I18N.t("copy_failed_allow_clipboard_permission_settings_plugins")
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
      added: I18N.t("added"),
      modified: I18N.t("modified"),
      deleted: I18N.t("deleted"),
      renamed: I18N.t("renamed"),
      copied: I18N.t("copied"),
      "type-changed": I18N.t("type_changed"),
    };
    return labels[status] || status || I18N.t("changed");
  }

  function renderPending() {
    const pending = s.sel && s.sel.pending;
    const commitMode = !!pending;
    s.mode = commitMode ? "commit" : "push";
    setText(el.commitsTitle, commitMode ? I18N.t("unpushed_commits_pushed_commit") : I18N.t("commits"));
    show(el.pendingCard, commitMode);
    const hasCommits = ((s.sel && s.sel.commits) || []).length > 0;
    show(el.commitsCard, !commitMode || hasCommits);
    if (!commitMode) return;
    el.pendingNotice.innerHTML = "";
    if (pending.warning) el.pendingNotice.appendChild(noticeNode("warn", pending.warning));
    setText(el.pendingSummary, (pending.amend ? "Amend · " : "") + I18N.t("files", { count: pending.fileCount || 0 }));
    setText(el.pendingMessage, pending.message ? pending.message : I18N.t("commit_message_empty"));
    el.pendingMessage.title = pending.message || "";
    el.pendingFiles.innerHTML = "";
    const files = pending.changes || [];
    if (!files.length) {
      const empty = document.createElement("div");
      empty.className = "empty-commits";
      empty.textContent = pending.amend ? I18N.t("no_file_changes_commit_message_amended_only") : I18N.t("no_file_changes");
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

  // Compact one-line statuses under the card title: the dirty working-tree
  // reminder and the auto-fetch note. Full-width notice boxes are reserved for
  // things that need attention (missing Change-Id, detached HEAD, closed Change).
  function renderCommitsMeta(sel, commitMode) {
    if (!el.commitsMeta) return;
    el.commitsMeta.innerHTML = "";
    const items = [];
    if (!commitMode && sel.dirtyFiles > 0 && !s.amendConfirm) {
      items.push({ cls: "", text: I18N.t("commits_meta_dirty", { count: sel.dirtyFiles }) });
    }
    if (sel.fetchNote && sel.fetchNote.text) {
      items.push({
        cls: sel.fetchNote.ok ? "" : " meta-warn",
        text: sel.fetchNote.text,
        title: sel.fetchNote.text,
      });
    }
    for (const item of items) {
      const span = document.createElement("span");
      span.className = "commit-meta-item" + item.cls;
      span.textContent = item.text;
      if (item.title) span.title = item.title;
      el.commitsMeta.appendChild(span);
    }
    show(el.commitsMeta, items.length > 0);
  }

  function renderCommits() {
    const sel = s.sel || {};
    const commitMode = s.mode === "commit";
    const commits = sel.commits || [];
    // Known non-Gerrit remote: only the blocked reason is shown (footer +
    // preview error). Commit-card notices, counts and the precheck row all
    // describe a refs/for/ push that cannot happen, so they stay hidden.
    const blocked = !!sel.pushBlocked;
    el.commitList.innerHTML = "";
    el.commitsNotice.innerHTML = "";
    const oldPanel = el.commitsCard.querySelector(".amend-confirm");
    if (oldPanel) oldPanel.remove();
    const oldRecover = el.commitsCard.querySelector(".recover-panel");
    if (oldRecover) oldRecover.remove();
    if (s.amendConfirm && !canAmendPush()) {
      s.amendConfirm = false;
      s.amendSel = null;
    }
    renderCommitsMeta(sel, commitMode);
    if (!sel.baseFound && commits.length && !blocked) {
      el.commitsNotice.appendChild(
        noticeNode(
          "warn",
          I18N.t("remote_tracking_branch_not_found_ahead_commits", { remote: sel.remote, target: sel.target, count: commits.length })
        )
      );
    }
    if (sel.commitsTruncated && commits.length && !blocked) {
      el.commitsNotice.appendChild(
        noticeNode(
          "warn",
          commitMode
            ? I18N.t("current_branch_commits_ahead_only_latest_are_2", { remote: sel.remote, target: sel.target, ahead: sel.aheadCount, shown: commits.length })
            : I18N.t("current_branch_commits_ahead_only_latest_are", { remote: sel.remote, target: sel.target, ahead: sel.aheadCount, shown: commits.length })
        )
      );
    }
    if (sel.branch === "HEAD" && !blocked) {
      el.commitsNotice.appendChild(noticeNode("warn", I18N.t("detached_head_selected_commit_will_be_pushed")));
    }
    if (sel.dirtyFiles > 0 && !commitMode) {
      // The dirty reminder lives in the compact meta line; during amend
      // confirmation the panel itself lists the worktree changes.
      // Amend-and-push: fold the tracked worktree changes into HEAD and send
      // a new patch set of the same Change (message + Change-Id preserved).
      if (canAmendPush()) {
        const row = document.createElement("div");
        row.className = "amend-row";
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "btn";
        btn.textContent = s.amendConfirm ? I18N.t("collapse_amend_confirmation") : I18N.t("amend_update_patch_set");
        btn.disabled = s.pushing;
        btn.title = I18N.t("fold_tracked_working_tree_changes_head_keeping");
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
          busy.textContent = I18N.t("amending_pushing");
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

    if (missing.length && !blocked) {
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
        ? I18N.t("existing_unpushed_commits_have_no_change_id", { count: missing.length })
        : I18N.t("commits_push_have_no_change_id_gerrit", { count: missing.length });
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
        btn.textContent = I18N.t("amend_head_add_change_id");
        btn.disabled = s.amending;
        btn.title = I18N.t("git_commit_amend_no_edit_installed_commit");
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
          busy.textContent = I18N.t("amending");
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
        sub.textContent = I18N.t("install_commit_msg_hook_run_repository_root");
        body.appendChild(sub);
        const code = document.createElement("code");
        code.className = "inline-code";
        code.textContent = sel.hookHint;
        body.appendChild(code);
        const sub2 = document.createElement("div");
        sub2.className = "notice-sub";
        sub2.textContent = I18N.t("then_run_git_commit_amend_no_edit");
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
      ackText.textContent = I18N.t("i_understand_risk_still_push_commits_without");
      ack.appendChild(cb);
      ack.appendChild(ackText);
      body.appendChild(ack);
      box.appendChild(icon);
      box.appendChild(body);
      el.commitsNotice.appendChild(box);
    }

    // Dry-run precheck row + closed-change recovery (server state via SSH).
    if (commits.length && !s.amendConfirm && !blocked) {
      el.commitsNotice.appendChild(precheckRow());
      const closed = closedIncluded();
      // Closed changes raise no panel inside the form any more: clicking push
      // opens the second-level handling page (enterIntercept). Counts/badges
      // still follow the range the push would actually carry.
      const tipCommit = (commitMode ? commits : includedCommits())[0];
      const older = closed.filter((c) => !tipCommit || c.hash !== tipCommit.hash);
      if (older.length) {
        el.commitsNotice.appendChild(
          noticeNode(
            "warn",
            I18N.t("earlier_commits_belong_abandoned_changes_click_push", {
              count: older.length,
              changes: joinList(older.map((c) => I18N.t("abandoned_2", { number: c.number }))),
            })
          )
        );
      }
    }

    if (commits.length) {
      const aheadTotal = sel.aheadCount || commits.length;
      let summary = commitMode
        ? I18N.t("existing_unpushed_commits", { count: aheadTotal })
        : I18N.t("pushing_commits", {
          included: sel.commitsTruncated ? includedCount() : included.length,
          total: sel.commitsTruncated ? aheadTotal : commits.length,
        });
      if (missing.length && !blocked) summary += I18N.t("missing_change_id", { count: missing.length });
      setText(el.commitSummary, blocked ? "" : summary);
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
      subject.textContent = commit.subject || I18N.t("no_commit_message");
      const meta = document.createElement("div");
      meta.className = "commit-meta";
      meta.textContent = shortHash(commit.hash) + " · " + (commit.author || "") + " · " + formatDate(commit.date);
      meta.title = commit.hash + (commit.email ? " · " + commit.email : "");
      main.appendChild(subject);
      // Second line: meta left, verdict badges right in one horizontal row,
      // so each commit costs two lines instead of a tall badge column.
      const line2 = document.createElement("div");
      line2.className = "commit-line2";
      line2.appendChild(meta);
      main.appendChild(line2);

      const badges = document.createElement("div");
      badges.className = "commit-badges";
      if (i === idx && !commitMode) {
        const tipBadge = document.createElement("span");
        tipBadge.className = "badge tip";
        tipBadge.textContent = I18N.t("push_up_here");
        badges.appendChild(tipBadge);
      }
      const cid = document.createElement("span");
      cid.className = "badge " + (commit.hasChangeId ? "ok" : "missing");
      cid.textContent = commit.hasChangeId ? "Change-Id ✓" : I18N.t("missing_change_id_2");
      badges.appendChild(cid);
      const verdict = verdictOf(commit.hash);
      if (verdict && VERDICT_LABELS[verdict]) {
        const vb = document.createElement("span");
        vb.className = "badge verdict-" + verdict;
        vb.textContent = VERDICT_LABELS[verdict];
        const info = precheckInfoOf(commit.hash);
        if (info && verdict === "branch-mismatch") {
          const kind = closedKind(info);
          const stLabel = kind === "merged" ? I18N.t("merged") : kind === "abandoned" ? I18N.t("abandoned") : I18N.t("review");
          vb.title = I18N.t("commit_s_change_id_has_change_gerrit", { number: info.number, branch: info.branch, status: stLabel, target: normalizeTargetLabel(el.targetInput.value) });
        } else if (info && verdict === "merged") {
          vb.title = I18N.t("original_change_merged_branch_commit_already_remote", { number: info.number, branch: info.branch });
        } else if (info && verdict === "abandoned") {
          vb.title = I18N.t("original_change_abandoned_gerrit_rejects_new_patch", { number: info.number });
        }
        badges.appendChild(vb);
      }

      line2.appendChild(badges);
      row.appendChild(radio);
      row.appendChild(main);
      el.commitList.appendChild(row);
    });

    if (!commits.length && !commitMode && !blocked) {
      const empty = document.createElement("div");
      empty.className = "empty-commits";
      empty.textContent = I18N.t("no_commits_push_current_branch_not_ahead", { remote: sel.remote || "origin", target: sel.target || "master" });
      el.commitList.appendChild(empty);
    }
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
    panel.appendChild(title);
    const sub = document.createElement("div");
    sub.className = "notice-sub";
    sub.textContent = I18N.t("select_files_fold_including_staged_changes_unchecked");
    panel.appendChild(sub);
    const selectRow = document.createElement("div");
    selectRow.className = "amend-select-row";
    const allWrap = document.createElement("label");
    allWrap.className = "amend-select-all";
    const all = document.createElement("input");
    all.type = "checkbox";
    const allText = document.createElement("span");
    allText.textContent = I18N.t("select_all");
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
      tr.textContent = I18N.t("too_many_files_showing_first_selections_select", { shown: files.length, total: wt.total });
      panel.appendChild(tr);
    }
    const actions = document.createElement("div");
    actions.className = "amend-confirm-actions";
    const ok = document.createElement("button");
    ok.type = "button";
    ok.className = "btn primary";
    ok.textContent = I18N.t("confirm_amend_push");
    ok.addEventListener("click", doAmendPush);
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.className = "btn";
    cancel.textContent = I18N.t("cancel");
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
      title.textContent = I18N.t("fold_changes_files_head_keeping_commit_message", {
        count: selected.size,
        hash: shortHash(head.hash),
        subject: head.subject || "",
        remote: sel.remote || "origin",
        dest: dest,
      });
      count.textContent = I18N.t("files_selected", { selected: selected.size, total: files.length });
      all.checked = files.length > 0 && selected.size === files.length;
      all.indeterminate = selected.size > 0 && selected.size < files.length;
      const missingReq = missingRequiredFields();
      ok.disabled = s.pushing || selected.size === 0 || missingReq.length > 0;
      ok.title = selected.size === 0
        ? I18N.t("select_least_one_file_include")
        : missingReq.length ? I18N.t("required_fields_are_empty", { fields: joinList(missingReq.map((f) => f.label)) }) : "";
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
    const missingReq = missingRequiredFields();
    if (missingReq.length) {
      toast(I18N.t("required_fields_are_empty", { fields: joinList(missingReq.map((f) => f.label)) }));
      return;
    }
    s.pushing = true;
    s.amendPushing = true;
    s.amendConfirm = false;
    s.amendSel = null;
    s.pushId += 1;
    s.lastAmendPaths = paths;
    s.lastPushOp = "amend-push";
    s.closedChange = null;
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

  // Required review fields (Settings › Plugins › Gerrit Push). The backend
  // gates every push on the same rules; the page mirrors them so the button,
  // field marks and footer explain the block before anything is sent.
  const REQUIRED_FIELDS = [
    { key: "reviewers", get label() { return I18N.t("reviewers"); }, filled: (v) => parseTokens(v).length > 0 },
    { key: "cc", get label() { return I18N.t("cc"); }, filled: (v) => parseTokens(v).length > 0 },
    { key: "topic", label: "Topic", filled: (v) => !!v.trim() },
    { key: "hashtags", label: "Hashtags", filled: (v) => parseTokens(v).some((t) => t.replace(/^#+/, "") !== "") },
  ];

  function missingRequiredFields() {
    const flags = (s.sel && s.sel.required) || {};
    return REQUIRED_FIELDS.filter((f) => flags[f.key] && !f.filled(el[f.key].value));
  }

  function renderRequiredMarks() {
    const flags = (s.sel && s.sel.required) || {};
    for (const f of REQUIRED_FIELDS) {
      const on = !!flags[f.key];
      const mark = el["req" + f.key.charAt(0).toUpperCase() + f.key.slice(1)];
      show(mark, on);
      const empty = on && !f.filled(el[f.key].value);
      show(el[f.key + "Error"], empty);
      el[f.key].classList.toggle("invalid", empty);
    }
    // 「可选」 would contradict the 必填 badge next to it.
    show(el.topicSub, !flags.topic);
    show(el.hashtagsSub, !flags.hashtags);
  }

  function updatePushEnabled() {
    renderRequiredMarks();
    const commitMode = s.mode === "commit";
    const pending = s.sel && s.sel.pending;
    const missingReq = missingRequiredFields();
    const programs = (s.sel && s.sel.programs) || null;
    const gitBlocked = !!(programs && programs.git && programs.git !== "ready");
    // Handling page still blocked: the abandoned Change must be resolved above
    // first, so the footer push button must not look like a dead click.
    const interceptBlocked = !!(s.sel && s.intercept && !s.pushing && closedIncluded().length);
    let disabled = false;
    if (s.pushing || s.amendConfirm) {
      disabled = true;
    } else if (!s.sel || s.sel.fatal || s.fatal) {
      disabled = true;
    } else if (s.loading) {
      disabled = true;
    } else if (s.sel.pushBlocked) {
      disabled = true;
    } else if (interceptBlocked) {
      disabled = true;
    } else if (gitBlocked) {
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
      if (precheckAllNoop()) disabled = true;
    }
    // Required review fields gate every push path, including the handling page.
    if (missingReq.length) disabled = true;
    // Closed changes no longer disable push: clicking it opens the
    // second-level handling page (recover / re-precheck / push again).
    el.btnPush.disabled = disabled;
    el.btnPush.title = disabled && interceptBlocked ? I18N.t("resolve_abandoned_change_before_pushing") : "";
    el.btnBack.disabled = s.pushing;
    el.btnRefresh.disabled = s.pushing || !!s.loading;
    el.btnPush.classList.toggle("busy", s.pushing);
    if (s.pushing) {
      el.btnPush.textContent = s.recoverBusy
        ? (s.recoverBusy.mode === "restore" ? I18N.t("restoring_change_pushing") : I18N.t("assigning_new_change_id_pushing"))
        : s.amendPushing ? I18N.t("amending_pushing_2") : commitMode ? I18N.t("committing_pushing") : I18N.t("pushing");
    } else {
      el.btnPush.textContent = commitMode ? I18N.t("commit_push_gerrit") : I18N.t("push_gerrit");
    }

    if (s.fatal || !s.sel) return;
    if (s.pushing) {
      if (s.recoverBusy) {
        setStatus(s.recoverBusy.mode === "restore" ? I18N.t("restoring_change_pushing") : I18N.t("assigning_new_change_id_pushing"), "");
      } else {
        setStatus(s.amendPushing ? I18N.t("amending_pushing_gerrit_please_wait") : commitMode ? I18N.t("committing_pushing_gerrit_please_wait") : I18N.t("pushing_gerrit_please_wait"), "");
      }
    } else if (s.loading) {
      setStatus(I18N.t("loading_repository_info"), "");
    } else if (s.amendConfirm) {
      setStatus(I18N.t("select_files_fold_head_review_list_confirm"), "");
    } else if (s.sel.pushBlocked) {
      setStatus(s.sel.pushBlocked, "error");
    } else if (missingReq.length) {
      setStatus(I18N.t("required_fields_are_empty_adjust_settings_plugins", { fields: joinList(missingReq.map((f) => f.label)) }), "error");
    } else if (s.intercept) {
      // On the handling page the footer describes the page state, not the
      // form-level "click push to enter" hint (which would be redundant).
      const c = closedIncluded();
      if (c.length) {
        const kind = closedKind(c[0]);
        setStatus(kind === "abandoned"
          ? I18N.t("intercepted_original_change_abandoned_resolve_it_above", { number: c[0].number })
          : I18N.t("intercepted_original_change_merged_resolve_it_above", { number: c[0].number }), "error");
      } else {
        setStatus(I18N.t("pre_check_passed_ready_push"), "ok");
      }
    } else if (precheckAllNoop()) {
      setStatus(I18N.t("commits_push_are_already_latest_patch_set"), "");
    } else if (closedIncluded().length) {
      setStatus(I18N.t("changes_push_are_abandoned_click_push_gerrit", { count: closedIncluded().length }), "error");
    } else if (commitMode && pending && pending.warning) {
      setStatus(pending.warning, "error");
    } else if (s.preview.error) {
      setStatus(s.preview.error, "error");
    } else if (!el.targetInput.value.trim()) {
      setStatus(I18N.t("enter_target_branch"), "error");
    } else if (commitMode) {
      const previous = s.sel.commits || [];
      const missing = previous.filter((c) => !c.hasChangeId);
      const count = pending ? pending.fileCount || 0 : 0;
      const together = previous.length ? I18N.t("together_existing_unpushed_commits", { count: previous.length }) : "";
      if (missing.length && !s.allowMissing) {
        setStatus(I18N.t("confirm_existing_unpushed_commits_missing_change_id"), "error");
      } else if (s.previewPending) {
        setStatus(
          I18N.t("will_commit_files_then_push", { count: count, together: together, remote: s.sel.remote, dest: "refs/for/" + normalizeTargetLabel(el.targetInput.value) }),
          ""
        );
      } else if (s.preview.destination) {
        setStatus(I18N.t("will_commit_files_then_push", { count: count, together: together, remote: s.sel.remote, dest: s.preview.destination }), "");
      } else {
        setStatus("", "");
      }
    } else if (!(s.sel.commits || []).length) {
      setStatus(I18N.t("no_commits_push"), "");
    } else {
      const inc = includedCommits();
      const missing = inc.filter((c) => !c.hasChangeId);
      if (missing.length && !s.allowMissing) {
        setStatus(I18N.t("confirm_commits_missing_change_id_first"), "error");
      } else if (s.previewPending) {
        setStatus(I18N.t("will_push_commits", { count: includedCount(), remote: s.sel.remote, dest: "refs/for/" + normalizeTargetLabel(el.targetInput.value) }), "");
      } else if (s.preview.destination) {
        setStatus(I18N.t("will_push_commits", { count: includedCount(), remote: s.sel.remote, dest: s.preview.destination }), "");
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

  const PROGRAM_NOTICE_KEYS = {
    git: {
      "not-granted": "program_git_not_granted_ui",
      "not-approved": "program_git_not_approved_ui",
      "changed": "program_git_changed_ui",
    },
    ssh: {
      "not-granted": "program_ssh_not_granted_ui",
      "not-approved": "program_ssh_not_approved_ui",
      "changed": "program_ssh_changed_ui",
    },
  };

  // Executable approval state from process.program-state (API 1.26): show why
  // git/ssh cannot run and offer the host re-approval prompt for not-approved.
  function renderProgramNotice() {
    const box = el.programNotice;
    if (!box) return;
    box.innerHTML = "";
    const programs = s.sel && s.sel.programs;
    if (!programs || s.fatal || !s.sel) {
      show(box, false);
      return;
    }
    const rows = [];
    for (const program of ["git", "ssh"]) {
      const state = programs[program] || "ready";
      if (state === "ready") continue;
      if (program === "ssh" && s.sel.precheckEnabled === false) continue;
      const key = (PROGRAM_NOTICE_KEYS[program] || {})[state];
      if (key) rows.push({ program, state, key });
    }
    if (!rows.length) {
      show(box, false);
      return;
    }
    for (const row of rows) {
      const notice = document.createElement("div");
      notice.className = "notice " + (row.program === "ssh" && row.state === "not-granted" ? "info" : "warn");
      const icon = document.createElement("span");
      icon.className = "notice-icon";
      icon.textContent = "!";
      const body = document.createElement("div");
      body.className = "notice-body";
      const title = document.createElement("div");
      title.className = "notice-title";
      title.textContent = I18N.t(row.key);
      body.appendChild(title);
      notice.appendChild(icon);
      notice.appendChild(body);
      if (row.state === "not-approved") {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "btn";
        btn.textContent = I18N.t(row.program === "git" ? "program_reapprove_git" : "program_reapprove_ssh");
        btn.disabled = !!s.programBusy;
        btn.addEventListener("click", () => {
          if (s.programBusy) return;
          s.programBusy = true;
          renderProgramNotice();
          send({ op: "approve-program", program: row.program });
        });
        notice.appendChild(btn);
      }
      box.appendChild(notice);
    }
    show(box, true);
  }

  function requestPreview() {
    if (!s.sel || s.sel.fatal || s.fatal) return;
    clearTimeout(previewTimer);
    if (s.sel.pushBlocked) {
      // Known non-Gerrit remote: never build a refs/for/ preview; show the
      // blocked reason in the preview error line and drop any in-flight one.
      s.previewId += 1;
      s.previewPending = false;
      s.preview = { destination: "", command: "", error: s.sel.pushBlocked };
      updatePreviewUI();
      updatePushEnabled();
      return;
    }
    s.previewPending = true;
    updatePushEnabled();
    previewTimer = setTimeout(sendPreview, 110);
  }

  function sendPreview() {
    if (!s.sel || s.sel.fatal || s.fatal) {
      s.previewPending = false;
      return;
    }
    if (s.sel.pushBlocked) {
      s.previewPending = false;
      s.preview = { destination: "", command: "", error: s.sel.pushBlocked };
      updatePreviewUI();
      updatePushEnabled();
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
    s.fatal = message || I18N.t("unknown_error");
    s.loading = false;
    show(el.loading, false);
    show(el.main, false);
    show(el.fatal, true);
    show(el.programNotice, false);
    setText(el.fatalText, message || I18N.t("unknown_error"));
    setText(el.repoPath, projectRoot || "");
    el.repoPath.title = projectRoot || "";
    el.btnRefresh.classList.remove("busy");
    el.btnRefresh.disabled = false;
    el.btnPush.disabled = true;
    show(el.btnBack, false);
    el.btnClose.textContent = I18N.t("close");
    setStatus("", "");
  }

  function reload() {
    // A state load is already in flight (initial page ready, or the reload an
    // open-push posts right after the page sends ready): ignore duplicate
    // reload/ready bursts so the backend is not asked to build the same state
    // (and run auto-fetch/precheck) twice.
    if (s.loading) return;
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
    s.precheck = null;
    s.precheckRunning = false;
    s.precheckSeq += 1;
    s.closedChange = null;
    s.intercept = false;
    s.recoverBusy = null;
    s.recoverCtx = null;
    stopRecoverTicker();
    s.lastAmendPaths = null;
    s.programBusy = false;
    // Invalidate any refresh still in flight so its state cannot replace init.
    s.activeRefreshId = -1;
    document.body.classList.remove("result-mode");
    show(el.resultView, false);
    show(el.formView, true);
    show(el.loading, true);
    show(el.fatal, false);
    show(el.main, false);
    show(el.btnBack, false);
    el.btnBack.textContent = I18N.t("back_edit");
    show(el.btnPush, true);
    el.btnClose.textContent = I18N.t("cancel");
    el.btnRefresh.disabled = true;
    el.btnRefresh.classList.add("busy");
    setStatus(I18N.t("loading_repository_info"), "");
    send({ op: "ready" });
  }

  function onState(msg) {
    const st = msg.state || {};
    if (msg.reason === "refresh") {
      if (typeof msg.id !== "number" || msg.id !== s.activeRefreshId) return;
      s.activeRefreshId = -1;
      // Verdicts belong to the previous remote / base / branch: drop them and
      // invalidate any precheck still in flight before the new state renders.
      s.precheck = null;
      s.precheckRunning = false;
      s.precheckSeq += 1;
    }
    if (st.lang) I18N.setLang(st.lang);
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
      el.btnBack.textContent = I18N.t("back_edit");
      show(el.btnPush, true);
      el.btnClose.textContent = I18N.t("cancel");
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
    setText(el.branchPill, st.branch === "HEAD" ? "detached HEAD" : I18N.t("branch", { branch: st.branch || "" }));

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
    s.programBusy = false;
    renderProgramNotice();

    renderAll();
    requestPreview();
    schedulePrecheck();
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
      el.btnClose.textContent = I18N.t("cancel");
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
      toast(msg.message || I18N.t("amended_head_change_id_added"));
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

  function onProgramResult(msg) {
    s.programBusy = false;
    if (s.sel && msg.programs) s.sel.programs = msg.programs;
    if (msg.message) toast(msg.message);
    renderProgramNotice();
    updatePushEnabled();
    if (msg.ok && msg.program === "ssh" && s.sel && s.sel.precheckEnabled !== false) schedulePrecheck();
  }

  // ---------------------------------------------------------------- precheck

  function schedulePrecheck() {
    clearTimeout(precheckTimer);
    precheckTimer = setTimeout(sendPrecheck, 250);
  }

  function sendPrecheck() {
    if (!s.sel || s.sel.fatal || s.fatal) return;
    if (s.sel && s.sel.precheckEnabled === false) return;
    if (s.sel.pushBlocked) {
      // A non-Gerrit remote has no Gerrit Change to query.
      s.precheck = null;
      s.precheckRunning = false;
      renderCommits();
      updatePushEnabled();
      return;
    }
    if (!((s.sel.commits || []).length)) {
      s.precheck = null;
      s.precheckRunning = false;
      renderCommits();
      updatePushEnabled();
      return;
    }
    s.precheckSeq += 1;
    s.precheckRunning = true;
    renderCommits();
    send({ op: "precheck", id: s.precheckSeq, form: collectForm() });
  }

  function onPrecheck(msg) {
    if (msg.id !== s.precheckSeq) return;
    s.precheckRunning = false;
    s.precheck = msg.ok ? msg : { ok: false, error: msg.error || I18N.t("pre_check_failed"), server: { available: false }, commits: [] };
    if (msg.ok && msg.fetch && s.sel) s.sel.fetchNote = msg.fetch;
    if (msg.baseChanged && s.sel && !s.pushing) {
      // The auto-fetch moved <remote>/<target>: reload the commit list (the
      // fresh state schedules the precheck again) instead of showing verdicts
      // for a stale range.
      refreshState({ repo: s.sel.repo, remote: s.sel.remote, target: el.targetInput.value.trim() });
      return;
    }
    renderCommits();
    updatePushEnabled();
    if (s.intercept) refreshIntercept();
  }

  function precheckInfoOf(hash) {
    const p = s.precheck;
    if (!p || !p.ok || !p.server || !p.server.available) return null;
    return (p.commits || []).find((c) => c.hash === hash) || null;
  }

  function verdictOf(hash) {
    const info = precheckInfoOf(hash);
    return info ? info.verdict : null;
  }

  function closedIncluded() {
    if (!s.sel) return [];
    const inc = s.mode === "commit" ? (s.sel.commits || []) : includedCommits();
    const out = [];
    for (const c of inc) {
      const info = precheckInfoOf(c.hash);
      // Merged into the target branch is skipped by Gerrit on push (and merged
      // elsewhere now reads branch-mismatch), so only abandoned needs handling.
      if (info && info.verdict === "abandoned") out.push(info);
    }
    return out;
  }

  // Precheck rows carry `verdict`; backend closed-change payloads carry the
  // server `status`. Normalize both so panels, labels and the footer read one
  // kind instead of guessing from a field the other message kind lacks.
  function closedKind(c) {
    if (!c) return null;
    if (c.verdict === "abandoned" || c.status === "ABANDONED") return "abandoned";
    if (c.verdict === "merged" || c.status === "MERGED") return "merged";
    return null;
  }

  // Every commit the push would carry is already the current patch set of
  // its change: Gerrit would reject with "no new changes", so say so instead
  // of letting the push button walk into a certain failure.
  function precheckAllNoop() {
    const p = s.precheck;
    if (!p || !p.ok || !p.server || !p.server.available) return false;
    if (s.sel && s.sel.precheckEnabled === false) return false;
    const inc = s.mode === "commit" ? (s.sel.commits || []) : includedCommits();
    if (!inc.length) return false;
    return inc.every((c) => { const info = precheckInfoOf(c.hash); return !!info && info.verdict === "noop"; });
  }

  function precheckRow() {
    const row = document.createElement("div");
    row.className = "precheck-row";
    const label = document.createElement("span");
    label.className = "precheck-label";
    const p = s.precheck;
    const off = !!(s.sel && s.sel.precheckEnabled === false);
    if (off) {
      label.textContent = I18N.t("pre_check_off_server_query_skipped_enable");
    } else if (s.precheckRunning) {
      label.textContent = I18N.t("pre_check_querying_gerrit_server_state");
    } else if (!p) {
      label.textContent = I18N.t("pre_check_not_run_yet");
    } else if (!p.ok) {
      label.textContent = I18N.t("pre_check_failed_2", { error: p.error || "" });
    } else if (!p.server || !p.server.available) {
      label.textContent = I18N.t("server_pre_check_unavailable_push_not_affected", { reason: (p.server && p.server.reason) || I18N.t("unknown_reason") });
    } else {
      const list = p.commits || [];
      // Count only the commits the push would actually carry, so the summary
      // matches 将推送 N 个提交 after the tip selection excludes some.
      const incHashes = new Set((s.mode === "commit" ? (s.sel.commits || []) : includedCommits()).map((c) => c.hash));
      const scoped = list.filter((c) => incHashes.has(c.hash));
      const count = (v) => scoped.filter((c) => c.verdict === v).length;
      let text = I18N.t("pre_check_new_update_patch_set", { new: count("new"), update: count("update") });
      if (count("noop")) text += I18N.t("up_date_2", { count: count("noop") });
      if (count("abandoned")) text += I18N.t("abandoned_3", { count: count("abandoned") });
      if (count("merged")) text += I18N.t("merged_skipped_push", { count: count("merged") });
      if (count("branch-mismatch")) text += I18N.t("branch_mismatch_2", { count: count("branch-mismatch") });
      label.textContent = text;
      if (count("abandoned") + count("branch-mismatch")) {
        label.className += " warn";
        label.title = I18N.t("abandoned_gerrit_rejects_new_patch_sets_click");
      }
    }
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "link-btn";
    btn.textContent = s.precheckRunning ? I18N.t("checking") : I18N.t("re_check");
    btn.disabled = s.precheckRunning || s.pushing;
    btn.classList.toggle("hidden", off);
    btn.title = I18N.t("query_each_change_id_s_gerrit_status");
    btn.addEventListener("click", sendPrecheck);
    row.appendChild(label);
    row.appendChild(btn);
    return row;
  }

  function recoverProgressText() {
    const started = (s.recoverBusy && s.recoverBusy.startedAt) || Date.now();
    const seconds = Math.max(0, Math.floor((Date.now() - started) / 1000));
    return I18N.t("recover_waiting_gerrit_elapsed", { duration: seconds + " s" });
  }

  function stopRecoverTicker() {
    if (recoverTimer) {
      clearInterval(recoverTimer);
      recoverTimer = 0;
    }
  }

  function startRecoverTicker() {
    stopRecoverTicker();
    recoverTimer = setInterval(() => {
      if (!s.pushing || !s.recoverBusy) {
        stopRecoverTicker();
        return;
      }
      const nodes = document.querySelectorAll(".recover-progress-text");
      for (const node of nodes) node.textContent = recoverProgressText();
    }, 1000);
  }

  // Rebuild the mounted recover panel in place from the current busy state
  // (disabled buttons, spinner and elapsed text) without touching the page.
  function refreshRecoverPanel() {
    const old = el.resultView.querySelector(".recover-panel");
    if (!old || !s.recoverCtx) return;
    old.replaceWith(recoverPanel(s.recoverCtx.change, s.recoverCtx.op, s.recoverCtx.paths, s.recoverCtx.allowNewId));
  }

  function recoverPanel(change, op, paths, allowNewId = true) {
    const panel = document.createElement("div");
    panel.className = "recover-panel";
    const abandoned = closedKind(change) === "abandoned";
    // While a recovery op is in flight both actions stay locked and show
    // progress: a second click would restore / rewrite the Change-Id again.
    const busyMode = s.pushing && s.recoverBusy ? s.recoverBusy.mode : "";
    const titleRow = document.createElement("div");
    titleRow.className = "recover-title-row";
    const title = document.createElement("div");
    title.className = "recover-title";
    title.textContent = abandoned
      ? I18N.t("original_change_abandoned", { number: change.number })
      : I18N.t("original_change_merged", { number: change.number });
    titleRow.appendChild(title);
    if (change.url) {
      const code = document.createElement("code");
      code.textContent = change.url;
      const copy = document.createElement("button");
      copy.type = "button";
      copy.className = "link-btn";
      copy.textContent = I18N.t("copy");
      copy.addEventListener("click", () => copyText(change.url));
      titleRow.appendChild(code);
      titleRow.appendChild(copy);
    }
    panel.appendChild(titleRow);
    const sub = document.createElement("div");
    sub.className = "recover-sub";
    sub.textContent = (abandoned
      ? I18N.t("gerrit_rejects_new_patch_sets_closed_change")
      : I18N.t("fix_already_remote_branch_so_its_patch"))
      + (allowNewId ? "" : I18N.t("new_change_id_only_rewrites_head_set"));
    panel.appendChild(sub);
    const actions = document.createElement("div");
    actions.className = "amend-confirm-actions";
    if (abandoned) {
      const restore = document.createElement("button");
      restore.type = "button";
      restore.className = "btn primary";
      restore.textContent = busyMode === "restore"
        ? I18N.t("restoring_change_pushing")
        : op === "amend-push" ? I18N.t("restore_change_update_patch_set") : I18N.t("restore_change_continue_push");
      restore.disabled = s.pushing;
      restore.classList.toggle("busy", busyMode === "restore");
      restore.title = I18N.t("gerrit_review_restore_restores_change_confirm_it");
      restore.addEventListener("click", () => doRecover("restore", op, paths));
      actions.appendChild(restore);
    }
    const newId = document.createElement("button");
    newId.type = "button";
    newId.className = "btn";
    newId.textContent = busyMode === "new-id" ? I18N.t("assigning_new_change_id_pushing") : I18N.t("new_change_id_submit_new_change");
    newId.disabled = s.pushing || !allowNewId;
    newId.classList.toggle("busy", busyMode === "new-id");
    newId.title = allowNewId
      ? I18N.t("amend_drops_old_change_id_commit_msg")
      : I18N.t("new_change_id_only_rewrites_head_latest");
    newId.addEventListener("click", () => doRecover("new-id", op, paths));
    actions.appendChild(newId);
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.className = "btn";
    cancel.textContent = I18N.t("cancel");
    cancel.disabled = s.pushing;
    cancel.addEventListener("click", () => {
      if (s.pushing) return;
      s.recoverCtx = null;
      panel.remove();
    });
    actions.appendChild(cancel);
    panel.appendChild(actions);
    if (busyMode) {
      const progress = document.createElement("div");
      progress.className = "recover-progress";
      const text = document.createElement("span");
      text.className = "recover-progress-text";
      text.textContent = recoverProgressText();
      progress.appendChild(text);
      panel.appendChild(progress);
    }
    return panel;
  }

  function doRecover(mode, op, paths) {
    if (s.pushing || !s.sel) return;
    s.pushing = true;
    s.amendPushing = op === "amend-push";
    s.recoverBusy = { mode: mode, startedAt: Date.now() };
    s.pushId += 1;
    s.lastPushOp = op;
    s.closedChange = null;
    const form = collectForm();
    // An amend that already rewrote HEAD (a previous committed result) leaves
    // the dialog's tip pointing at the pre-amend commit: the recovery must
    // push HEAD, not that stale commit, or it would update the Change with the
    // old content (or be refused as "only HEAD can be rewritten").
    if (s.lastResultCommitted) form.tip = null;
    form.recover = mode;
    if (op === "amend-push" && paths) form.amendPaths = paths;
    // Lock the panel and show the busy state before the round trip: restoring
    // a Change and rewriting a Change-Id are server-side side effects, and the
    // wait (SSH query + restore + push) can take several seconds.
    startRecoverTicker();
    refreshRecoverPanel();
    updatePushEnabled();
    send({ op: op, id: s.pushId, form: form });
  }

  function onClosedChange(msg) {
    s.closedChange = msg;
  }

  // The precheck switch and language setting live in Settings › Plugins; the
  // backend pushes their new values so an open dialog follows without reopen.
  function onSettingsChanged(msg) {
    if (msg.lang && msg.lang !== I18N.getLang()) {
      I18N.setLang(msg.lang);
      if (s.sel && !s.pushing) {
        // Re-request the state (including a fatal state) so backend-provided
        // texts and labels follow the new language.
        reload();
        return;
      }
      if (s.sel) {
        // A push is in flight: keep it running and only refresh the labels.
        renderCommits();
        renderProgramNotice();
        updatePushEnabled();
      }
    }
    if (!s.sel) return;
    s.sel.precheckEnabled = msg.precheck !== false;
    if (msg.autoFetch === false) s.sel.fetchNote = null;
    if (msg.required) s.sel.required = msg.required;
    if (s.sel.precheckEnabled) {
      schedulePrecheck();
    } else {
      // Invalidate any query in flight and drop server verdicts so panels,
      // badges and the push gate all fall back to local-only checks.
      s.precheckSeq += 1;
      s.precheck = null;
      s.precheckRunning = false;
    }
    renderCommits();
    renderProgramNotice();
    updatePushEnabled();
    if (s.intercept) refreshIntercept();
  }

  // ---------------------------------------------------------------- push

  function closedChangeText(c) {
    return closedKind(c) === "abandoned"
      ? I18N.t("original_change_abandoned_gerrit_rejects_new_patch_2", { number: c.number })
      : I18N.t("original_change_merged_fix_already_remote_branch", { number: c.number });
  }

  function headIsTip() {
    return !s.sel || !(s.sel.commits || []).length || !s.tip || s.tip === s.sel.commits[0].hash;
  }

  // Second-level handling page: pushing with a closed Change in range lands
  // here instead of calling git; recovery, re-precheck and re-push live on
  // this page so the form stays uncluttered.
  function enterIntercept(change) {
    s.pushId += 1;
    s.lastPushOp = "push";
    s.closedChange = { id: s.pushId, change: change };
    const text = closedChangeText(change);
    onPushResult({
      op: "push-result", id: s.pushId, ok: false, error: text, summary: text,
      output: "", links: [], command: s.preview.command || "", exitCode: null,
      durationMs: 0, destination: s.preview.destination || null,
      refspec: null, committed: false, commitHash: null, amended: false,
    });
    s.intercept = true;
    refreshIntercept();
  }

  function refreshIntercept() {
    if (!s.intercept) return;
    const closed = closedIncluded();
    s.recoverCtx = null;
    for (const sel of [".recover-panel", ".precheck-row", ".intercept-note"]) {
      const old = el.resultView.querySelector(sel);
      if (old) old.remove();
    }
    const head = el.resultView.querySelector(".result-head");
    const anchor = head && head.nextSibling ? head.nextSibling : null;
    const put = (node) => { if (anchor) el.resultView.insertBefore(node, anchor); else el.resultView.appendChild(node); };
    if (closed.length) {
      s.closedChange = { id: s.pushId, change: closed[0] };
      s.recoverCtx = { change: closed[0], op: "push", paths: null, allowNewId: headIsTip() };
      put(recoverPanel(closed[0], "push", null, headIsTip()));
      el.resultSubtitle.textContent = closedChangeText(closed[0]);
    } else {
      const note = document.createElement("div");
      note.className = "notice info intercept-note";
      const icon = document.createElement("span");
      icon.className = "notice-icon";
      icon.textContent = "i";
      const body = document.createElement("span");
      body.textContent = precheckAllNoop()
        ? I18N.t("pre_check_passed_commits_push_are_already")
        : I18N.t("re_check_passed_none_changes_push_are");
      note.appendChild(icon);
      note.appendChild(body);
      put(note);
      el.resultSubtitle.textContent = precheckAllNoop() ? I18N.t("pre_check_passed_already_latest_patch_set") : I18N.t("pre_check_passed_ready_push");
    }
    // Keep the command/output blocks honest about the current verdict: a stale
    // gate reason must not linger after a re-precheck cleared the change.
    if (closed.length) {
      setText(el.resultCmdLabel, I18N.t("push_command_not_run"));
      setText(el.resultOutputLabel, I18N.t("reason_git_push_not_run"));
      el.resultOutput.textContent = closedChangeText(closed[0]) + "\n\n" + I18N.t("was_intercepted_before_running_git_push_so");
    } else {
      setText(el.resultCmdLabel, precheckAllNoop() ? I18N.t("push_command_not_needed") : I18N.t("push_command_pending"));
      setText(el.resultOutputLabel, I18N.t("notes"));
      el.resultOutput.textContent = precheckAllNoop()
        ? I18N.t("commits_push_are_already_latest_patch_set_2")
        : I18N.t("re_check_passed_click_push_gerrit_bottom");
    }
    const firstBlock = el.resultView.querySelector(".result-block");
    const row = precheckRow();
    if (firstBlock) el.resultView.insertBefore(row, firstBlock); else el.resultView.appendChild(row);
    el.resultView.classList.toggle("fail", closed.length > 0);
    el.resultIcon.textContent = closed.length ? "✕" : "✓";
    el.resultTitle.textContent = closed.length ? I18N.t("push_intercepted") : I18N.t("pre_check_passed");
    show(el.btnPush, true);
    updatePushEnabled();
  }

  function doPush() {
    if (s.pushing || !s.sel || el.btnPush.disabled) return;
    const closed = closedIncluded();
    if (closed.length && s.mode !== "commit") {
      // Already on the handling page with the Change still blocked: the
      // recover buttons above are the only way forward, so do nothing.
      if (s.intercept) return;
      enterIntercept(closed[0]);
      return;
    }
    s.pushing = true;
    s.pushId += 1;
    s.lastPushOp = s.mode === "commit" ? "commit-push" : "push";
    s.closedChange = null;
    updatePushEnabled();
    send({ op: s.mode === "commit" ? "commit-push" : "push", id: s.pushId, form: collectForm() });
  }

  function showResult(msg) {
    s.result = msg;
    s.lastResultCommitted = !!msg.committed;
    s.recoverCtx = null;
    const oldRecover = el.resultView.querySelector(".recover-panel");
    if (oldRecover) oldRecover.remove();
    for (const sel of [".precheck-row", ".intercept-note"]) {
      const old = el.resultView.querySelector(sel);
      if (old) old.remove();
    }
    document.body.classList.add("result-mode");
    show(el.formView, false);
    show(el.resultView, true);
    // The push is no longer in flight: release the controls updatePushEnabled()
    // locked while it was running (the footer push button stays hidden here and
    // is recomputed when the form / handling page shows it again).
    el.btnBack.disabled = false;
    el.btnRefresh.disabled = false;
    el.btnPush.classList.remove("busy");
    show(el.btnBack, msg.committed ? !msg.ok : true);
    el.btnBack.textContent = msg.committed && !msg.ok ? I18N.t("continue_push") : I18N.t("back_edit");
    show(el.btnPush, false);
    el.btnClose.textContent = I18N.t("close");
    el.resultView.classList.toggle("fail", !msg.ok);
    el.resultIcon.textContent = msg.ok ? "✓" : "✕";
    el.resultTitle.textContent = msg.ok
      ? (msg.amended ? I18N.t("amended_pushed") : msg.committed ? I18N.t("committed_pushed") : I18N.t("pushed"))
      : (msg.amended
          ? (msg.committed ? I18N.t("amended_push_failed") : I18N.t("amend_failed"))
          : (msg.committed ? I18N.t("committed_push_failed") : s.mode === "commit" ? I18N.t("commit_failed") : I18N.t("push_failed")));
    const duration = formatDuration(msg.durationMs);
    el.resultSubtitle.textContent = msg.ok
      ? (msg.summary || I18N.t("push_complete")) + (duration ? I18N.t("took", { duration: duration }) : "")
      : (msg.error || I18N.t("push_failed"));
    // No exit code => git push never ran (a gate or validation intercepted):
    // label the planned command as not executed and explain why there is no
    // Git output, instead of leaving two empty shells.
    const executed = msg.exitCode != null;
    setText(el.resultCmdLabel, executed ? I18N.t("push_command") : I18N.t("push_command_not_run"));
    setText(el.resultCommand, msg.command || (executed ? "—" : I18N.t("no_push_command_generated")));
    if (msg.output) {
      setText(el.resultOutputLabel, I18N.t("git_output"));
      el.resultOutput.textContent = msg.output;
    } else if (executed) {
      setText(el.resultOutputLabel, I18N.t("git_output"));
      el.resultOutput.textContent = msg.ok ? I18N.t("no_output_git") : I18N.t("no_more_output");
    } else {
      setText(el.resultOutputLabel, I18N.t("reason_git_push_not_run"));
      el.resultOutput.textContent =
        (msg.error || msg.summary || I18N.t("push_not_run")) +
        "\n\n" + I18N.t("was_intercepted_before_running_git_push_so");
    }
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
      btn.textContent = I18N.t("copy");
      btn.addEventListener("click", () => copyText(url));
      row.appendChild(code);
      row.appendChild(btn);
      el.resultLinks.appendChild(row);
    }
    setStatus(
      msg.ok ? (msg.amended ? I18N.t("amended_pushed") : msg.committed ? I18N.t("committed_pushed") : I18N.t("pushed")) : (msg.error || I18N.t("push_failed")),
      msg.ok ? "ok" : "error"
    );
    el.resultView.scrollTop = 0;
  }

  function onPushResult(msg) {
    if (msg.id !== s.pushId) return;
    s.intercept = false;
    s.pushing = false;
    s.amendPushing = false;
    s.recoverBusy = null;
    stopRecoverTicker();
    showResult(msg);
    if (!msg.ok && s.closedChange && s.closedChange.id === msg.id) {
      // Amend already exists (committed) -> recovery only pushes; otherwise
      // repeat the original op so the amend flow keeps its checked paths.
      const op = msg.committed ? "push" : s.lastPushOp === "amend-push" ? "amend-push" : "push";
      const paths = op === "amend-push" ? s.lastAmendPaths : null;
      const head = el.resultView.querySelector(".result-head");
      // After an amend already rewrote HEAD, HEAD is what the recovery pushes.
      const headIsTip = s.lastResultCommitted || !s.sel || !(s.sel.commits || []).length || !s.tip || s.tip === s.sel.commits[0].hash;
      s.recoverCtx = { change: s.closedChange.change, op: op, paths: paths, allowNewId: headIsTip };
      const panel = recoverPanel(s.closedChange.change, op, paths, headIsTip);
      if (head && head.nextSibling) el.resultView.insertBefore(panel, head.nextSibling);
      else el.resultView.appendChild(panel);
    }
  }

  function backToForm() {
    // The handling page is mid-recovery: keep the progress visible until the
    // push result lands instead of leaving the half-finished page.
    if (s.pushing) return;
    s.closedChange = null;
    s.intercept = false;
    s.recoverCtx = null;
    const oldRecover = el.resultView.querySelector(".recover-panel");
    if (oldRecover) oldRecover.remove();
    for (const sel of [".precheck-row", ".intercept-note"]) {
      const old = el.resultView.querySelector(sel);
      if (old) old.remove();
    }
    if (s.lastResultCommitted) {
      s.lastResultCommitted = false;
      reload();
      return;
    }
    document.body.classList.remove("result-mode");
    show(el.resultView, false);
    show(el.formView, true);
    show(el.btnBack, false);
    el.btnBack.textContent = I18N.t("back_edit");
    show(el.btnPush, true);
    el.btnClose.textContent = I18N.t("cancel");
    requestPreview();
    updatePushEnabled();
    // A successful push changed server state: re-run the precheck when back
    // on the form so verdicts and counts reflect the new patch sets.
    if (s.result && s.result.ok) schedulePrecheck();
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
      case "program-result":
        onProgramResult(msg);
        break;
      case "precheck-result":
        onPrecheck(msg);
        break;
      case "closed-change":
        onClosedChange(msg);
        break;
      case "settings-changed":
        onSettingsChanged(msg);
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
