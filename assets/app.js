// ChromiumMemGuard UI. Talks to the Rust engine through wry IPC:
// window.ipc.postMessage(JSON.stringify({id, cmd, args})) -> window.__CG.onResponse
(function () {
  "use strict";

  var seq = 0;
  var pending = {};
  var state = {
    report: null,
    config: null,
    daemon: false,
    sessionFreed: 0,
    history: [],
    sortKey: "workingSetMb",
    sortDir: -1,
    logLines: [],
    lang: "zh",
    langApplied: false,
    busy: false,
    lastReportAt: null
  };

  // ---- i18n -----------------------------------------------------------

  var I18N = {
    zh: {
      cardProcs: "浏览器进程数", cardWs: "内存占用", cardPriv: "专属内存", cardFreed: "本次会话已释放",
      btnScan: "扫描", btnTrim: "释放内存", btnSettings: "设置",
      thProcess: "进程", thPid: "PID", thWs: "内存占用", thPrivate: "专属内存", thPeak: "峰值", thThreads: "线程", thState: "状态",
      logTitle: "日志", btnClear: "清空",
      settingsTitle: "设置", lblLang: "语言 / Language", lblMin: "最小内存 (MB)", lblTarget: "目标内存 (MB)", lblInterval: "扫描间隔 (秒)",
      lblProtectFg: "保护前台进程", lblAllowFg: "允许回收前台",
      btnSave: "保存", btnCancel: "取消",
      autoTrimOn: "自动回收已开启", autoTrimOff: "自动回收已关闭",
      freed: "已释放 {mb} MB",
      daemonOn: "停止自动回收", daemonOff: "开启自动回收",
      stateTrimmed: "已回收 {mb} MB", stateForeground: "前台", stateProtected: "受保护", stateCandidate: "空闲 • 可回收", stateBelow: "低于下限",
      btnRowTrim: "回收",
      chartCollecting: "正在收集历史数据…",
      hintIdle: "空闲", hintWorking: "处理中…", hintScanning: "扫描中…", hintTrimming: "回收中…",
      hintMin: "低于此值的进程不回收。调小更激进，调大更保守。默认 64 MB。",
      hintTarget: "回收的软目标（MB）；实际释放量由系统决定，不保证压到该值。默认 16 MB。",
      hintInterval: "自动回收多久扫描一次。默认 30 秒。",
      toastFreed: "已释放 {mb} MB，共 {n} 个进程", toastNothing: "无需回收（均低于下限）",
      toastPidFreed: "进程 {pid}：已释放 {mb} MB", toastPidNone: "进程 {pid}：无可释放页面",
      toastDaemonOn: "自动回收已启动", toastDaemonOff: "自动回收已停止",
      toastSaved: "设置已保存", savedTo: "已保存到 {path}"
    },
    en: {
      cardProcs: "Browser processes", cardWs: "Working set", cardPriv: "Private bytes", cardFreed: "Freed this session",
      btnScan: "Scan", btnTrim: "Trim idle", btnSettings: "Settings",
      thProcess: "Process", thPid: "PID", thWs: "Working set", thPrivate: "Private", thPeak: "Peak", thThreads: "Threads", thState: "State",
      logTitle: "Log", btnClear: "Clear",
      settingsTitle: "Settings", lblLang: "Language / 语言", lblMin: "Minimum working set (MB)", lblTarget: "Target working set (MB)", lblInterval: "Scan interval (seconds)",
      lblProtectFg: "Protect foreground process", lblAllowFg: "Allow trimming foreground",
      btnSave: "Save", btnCancel: "Cancel",
      autoTrimOn: "auto-trim on", autoTrimOff: "auto-trim off",
      freed: "freed {mb} MB",
      daemonOn: "Stop auto-trim", daemonOff: "Start auto-trim",
      stateTrimmed: "trimmed {mb} MB", stateForeground: "foreground", stateProtected: "protected", stateCandidate: "idle • candidate", stateBelow: "below minimum",
      btnRowTrim: "Trim",
      chartCollecting: "collecting history…",
      hintIdle: "idle", hintWorking: "working…", hintScanning: "scanning…", hintTrimming: "trimming…",
      hintMin: "Processes below this are left alone. Lower = more aggressive. Default 64 MB.",
      hintTarget: "Soft goal after trimming (MB); the OS decides how much can be evicted. Default 16 MB.",
      hintInterval: "How often auto-trim scans. Default 30 s.",
      toastFreed: "freed {mb} MB across {n} process(es)", toastNothing: "nothing to trim (all below minimum)",
      toastPidFreed: "pid {pid}: freed {mb} MB", toastPidNone: "pid {pid}: no pages to release",
      toastDaemonOn: "auto-trim started", toastDaemonOff: "auto-trim stopped",
      toastSaved: "settings saved", savedTo: "saved to {path}"
    }
  };

  function t(key, params) {
    var dict = I18N[state.lang] || I18N.zh;
    var s = dict[key] !== undefined ? dict[key] : (I18N.zh[key] !== undefined ? I18N.zh[key] : key);
    if (params) {
      for (var k in params) {
        s = s.split("{" + k + "}").join(params[k]);
      }
    }
    return s;
  }

  function applyLanguage(lang) {
    if (lang !== "zh" && lang !== "en") { lang = "zh"; }
    if (state.lang === lang && state.langApplied) { return; }
    state.lang = lang;
    state.langApplied = true;
    var nodes = document.querySelectorAll("[data-i18n]");
    for (var i = 0; i < nodes.length; i++) {
      var key = nodes[i].getAttribute("data-i18n");
      if (I18N[lang][key] !== undefined) { nodes[i].textContent = I18N[lang][key]; }
    }
    var sel = $("s-lang");
    if (sel) { sel.value = lang; }
    document.documentElement.lang = lang;
    $("hint").textContent = t("hintIdle");
    renderCards();
    renderTable();
    renderChart();
    renderLog(state.logLines);
  }

  // ---- bridge -----------------------------------------------------------

  window.__CG = window.__CG || {};
  window.__CG.onResponse = function (msg) {
    var p = pending[msg.id];
    if (!p) { return; }
    delete pending[msg.id];
    if (msg.ok) { p.resolve(msg.data); } else { p.reject(new Error(msg.error || "request failed")); }
  };

  // Answer a page evaluation requested through the HTTP API. The value is
  // shipped back over the same IPC channel as any other response.
  window.__CG.eval = function (seq, value) {
    var text;
    try { text = JSON.stringify(value === undefined ? null : value); }
    catch (e) { text = String(value); }
    try {
      window.ipc.postMessage(JSON.stringify({ id: 0, cmd: "cg_eval", args: { seq: seq, value: text } }));
    } catch (e) { /* page bridge unavailable */ }
  };

  // Exposed for CDP-driven verification of the real request path.
  window.__CG.api = api;

  // Called by the Rust event loop after an auto-trim round.
  window.__CG.onTick = function (report) {
    applyReport(report);
    refreshLog();
  };

  function api(cmd, args) {
    var id = ++seq;
    return new Promise(function (resolve, reject) {
      pending[id] = { resolve: resolve, reject: reject };
      window.ipc.postMessage(JSON.stringify({ id: id, cmd: cmd, args: args || {} }));
    });
  }

  // ---- helpers ----------------------------------------------------------

  function $(id) { return document.getElementById(id); }

  function fmt(mb) {
    if (mb === null || mb === undefined || isNaN(mb)) { return "-"; }
    if (mb >= 1024) { return (mb / 1024).toFixed(2) + " GB"; }
    return mb.toFixed(1) + " MB";
  }

  function esc(s) {
    return String(s).replace(/[&<>"]/g, function (c) {
      return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c];
    });
  }

  var toastTimer = null;
  function toast(text, isErr) {
    var el = $("toast");
    el.textContent = text;
    el.className = "toast" + (isErr ? " err" : "");
    el.hidden = false;
    el.style.opacity = "1";
    if (toastTimer) { clearTimeout(toastTimer); }
    toastTimer = setTimeout(function () {
      el.style.opacity = "0";
      setTimeout(function () { el.hidden = true; }, 220);
    }, 2600);
  }

  // ---- rendering --------------------------------------------------------

  function renderCards() {
    var r = state.report;
    $("c-procs").textContent = r ? String(r.processCount) : "-";
    $("c-ws").textContent = r ? fmt(r.totalWorkingSetMb) : "-";
    $("c-priv").textContent = r ? fmt(r.totalPrivateMb) : "-";
    $("c-freed").textContent = fmt(state.sessionFreed);
    $("pill-freed").textContent = t("freed", { mb: state.sessionFreed.toFixed(1) });

    var d = $("pill-daemon");
    d.textContent = state.daemon ? t("autoTrimOn") : t("autoTrimOff");
    d.className = "pill" + (state.daemon ? " on" : "");
    $("b-daemon").textContent = state.daemon ? t("daemonOn") : t("daemonOff");
    $("b-daemon").classList.toggle("on", state.daemon);

  }

  function stateBadge(row) {
    if (row.trimmedMb) { return '<span class="state trim">' + t("stateTrimmed", { mb: row.trimmedMb.toFixed(1) }) + "</span>"; }
    if (row.foreground) { return '<span class="state fg">' + t("stateForeground") + "</span>"; }
    if (row.protected) { return '<span class="state fg">' + t("stateProtected") + "</span>"; }
    if (row.eligible) { return '<span class="state elig">' + t("stateCandidate") + "</span>"; }
    return '<span class="state">' + t("stateBelow") + "</span>";
  }

  function renderTable() {
    var r = state.report;
    var tbody = $("tbody");
    if (!r) { tbody.innerHTML = ""; return; }

    var rows = r.rows.slice();
    var key = state.sortKey;
    rows.sort(function (a, b) {
      var x = a[key], y = b[key];
      if (typeof x === "string") { return x.localeCompare(y) * state.sortDir; }
      return ((x || 0) - (y || 0)) * state.sortDir;
    });

    var max = 1;
    for (var i = 0; i < rows.length; i++) { if (rows[i].workingSetMb > max) { max = rows[i].workingSetMb; } }

    var html = "";
    for (var j = 0; j < rows.length; j++) {
      var p = rows[j];
      var bar = Math.max(2, Math.round((p.workingSetMb / max) * 90));
      html += "<tr>" +
        '<td><span class="name">' + esc(p.name) + '</span></td>' +
        "<td>" + p.pid + "</td>" +
        '<td class="num"><div class="ws"><span>' + p.workingSetMb.toFixed(1) + " MB</span>" +
          '<span class="bar" style="width:' + bar + 'px"></span></div></td>' +
        "<td class=\"num\">" + p.privateMb.toFixed(1) + "</td>" +
        "<td class=\"num\">" + p.peakMb.toFixed(1) + "</td>" +
        "<td class=\"num\">" + p.threads + "</td>" +
        "<td>" + stateBadge(p) + "</td>" +
        '<td class="act"><button data-pid="' + p.pid + '" ' +
          (state.busy || p.foreground || p.protected || !p.eligible ? "disabled" : "") + ">" + t("btnRowTrim") + "</button></td>" +
        "</tr>";
    }
    tbody.innerHTML = html;

    var ths = document.querySelectorAll("th.sortable");
    for (var k = 0; k < ths.length; k++) {
      ths[k].classList.toggle("active", ths[k].getAttribute("data-sort") === key);
    }
  }

  function renderChart() {
    var c = $("chart");
    var dpr = window.devicePixelRatio || 1;
    var w = c.clientWidth || c.parentElement.clientWidth - 16;
    var h = 110;
    c.width = Math.max(80, w) * dpr;
    c.height = h * dpr;
    var g = c.getContext("2d");
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.clearRect(0, 0, w, h);

    var data = state.history;
    if (data.length < 2) {
      g.fillStyle = "#8494a8";
      g.font = "11px Segoe UI";
      g.fillText(t("chartCollecting"), 8, h / 2);
      return;
    }

    var max = 0, min = Infinity;
    for (var i = 0; i < data.length; i++) {
      if (data[i] > max) { max = data[i]; }
      if (data[i] < min) { min = data[i]; }
    }
    var pad = (max - min) * 0.15 || max * 0.1 || 1;
    max += pad; min = Math.max(0, min - pad);

    var padL = 46, padB = 16, padT = 8;
    var plotW = w - padL - 6, plotH = h - padB - padT;

    g.strokeStyle = "#26303f";
    g.lineWidth = 1;
    g.beginPath();
    for (var grid = 0; grid <= 3; grid++) {
      var gy = padT + (plotH * grid) / 3;
      g.moveTo(padL, gy); g.lineTo(w - 6, gy);
    }
    g.stroke();

    g.fillStyle = "#8494a8";
    g.font = "10px Segoe UI";
    for (var gl = 0; gl <= 3; gl++) {
      var val = max - ((max - min) * gl) / 3;
      g.fillText(fmt(val), 4, padT + (plotH * gl) / 3 + 3);
    }

    g.beginPath();
    for (var j = 0; j < data.length; j++) {
      var x = padL + (plotW * j) / (data.length - 1);
      var y = padT + plotH * (1 - (data[j] - min) / (max - min));
      if (j === 0) { g.moveTo(x, y); } else { g.lineTo(x, y); }
    }
    g.strokeStyle = "#3b82f6";
    g.lineWidth = 2;
    g.stroke();

    g.lineTo(padL + plotW, padT + plotH);
    g.lineTo(padL, padT + plotH);
    g.closePath();
    g.fillStyle = "rgba(59,130,246,.14)";
    g.fill();
  }

  function renderLog(lines) {
    var el = $("log");
    var text = lines.join("\n");
    if (el.textContent !== text) {
      el.textContent = text;
      el.scrollTop = el.scrollHeight;
    }
  }

  function applyReport(r) {
    if (!r) { return; }
    // `at` is only second-resolution; a scan and a trim in the same second
    // would otherwise be treated as the same report and skip the table update.
    var same = state.report && state.report.seq !== undefined && state.report.seq === r.seq;
    state.report = r;
    if (!same) {
      state.history.push(r.totalWorkingSetMb);
      if (state.history.length > 120) { state.history.shift(); }
      state.lastReportAt = r.at;
    }
    renderCards();
    if (!same) {
      renderTable();
      renderChart();
    }
  }

  // ---- actions ----------------------------------------------------------

  function setBusy(busy) {
    state.busy = busy;
    $("b-scan").disabled = busy;
    $("b-trim").disabled = busy;
    $("b-daemon").disabled = busy;
    $("hint").textContent = busy ? t("hintWorking") : t("hintIdle");
    renderTable();
  }

  function refreshStatus() {
    return api("status").then(function (s) {
      state.config = s.config;
      state.daemon = !!s.daemon;
      state.sessionFreed = s.sessionFreedMb || 0;
      applyLanguage(s.config && s.config.language);
      if (s.report) { applyReport(s.report); }
      renderCards();
    }).catch(function () {});
  }

  function refreshLog() {
    return api("log").then(function (l) {
      state.logLines = l.lines || [];
      renderLog(state.logLines);
    }).catch(function () {});
  }

  function doScan() {
    setBusy(true);
    $("hint").textContent = t("hintScanning");
    return api("scan").then(function (r) {
      applyReport(r);
      refreshLog();
    }).catch(function (e) { toast(e.message, true); })
      .then(function () { setBusy(false); });
  }

  function doTrimIdle() {
    setBusy(true);
    $("hint").textContent = t("hintTrimming");
    return api("trim", { all: true }).then(function (r) {
      applyReport(r);
      refreshLog();
      if (r.freedMb > 0) { toast(t("toastFreed", { mb: r.freedMb.toFixed(1), n: r.trimmedCount })); }
      else { toast(t("toastNothing")); }
      refreshStatus();
    }).catch(function (e) { toast(e.message, true); })
      .then(function () { setBusy(false); });
  }

  function doTrimOne(pid) {
    setBusy(true);
    return api("trim", { pids: [pid] }).then(function (r) {
      applyReport(r);
      refreshLog();
      refreshStatus();
      if (r.freedMb > 0) { toast(t("toastPidFreed", { pid: pid, mb: r.freedMb.toFixed(1) })); }
      else { toast(t("toastPidNone", { pid: pid })); }
    }).catch(function (e) { toast(e.message, true); })
      .then(function () { setBusy(false); });
  }

  function toggleDaemon() {
    var on = !state.daemon;
    return api("daemon", { on: on }).then(function () {
      state.daemon = on;
      renderCards();
      toast(on ? t("toastDaemonOn") : t("toastDaemonOff"));
      refreshLog();
    }).catch(function (e) { toast(e.message, true); });
  }



  function openDrawer() {
    var cfg = state.config || {};
    $("s-min").value = cfg.minWorkingSetMb || 64;
    $("s-target").value = cfg.targetWorkingSetMb || 16;
    $("s-interval").value = cfg.intervalSecs || 30;
    $("s-lang").value = cfg.language || "zh";
    $("s-fg").checked = cfg.protectForeground !== false;
    $("s-allowfg").checked = !!cfg.allowForeground;
    $("cfg-path").textContent = "";
    $("drawer").hidden = false;
  }

  function collectDrawer() {
    return {
      minWorkingSetMb: Math.max(1, parseInt($("s-min").value, 10) || 64),
      targetWorkingSetMb: Math.max(1, parseInt($("s-target").value, 10) || 16),
      intervalSecs: Math.max(5, parseInt($("s-interval").value, 10) || 30),
      protectForeground: $("s-fg").checked,
      allowForeground: $("s-allowfg").checked,
      language: $("s-lang").value
    };
  }

  function saveDrawer() {
    var cfg = collectDrawer();
    return api("save_config", cfg).then(function (r) {
      $("cfg-path").textContent = t("savedTo", { path: r.path });
      applyLanguage(cfg.language);
      return refreshStatus();
    }).then(function () {
      toast(t("toastSaved"));
    }).catch(function (e) { toast(e.message, true); });
  }

  // ---- self test --------------------------------------------------------

  // Runs inside the app; results are reported back through IPC so the Rust
  // side can assert on them headlessly (--selftest).
  window.__CG.selftest = function () {
    var checks = [];
    function check(name, ok, detail) { checks.push({ name: name, ok: !!ok, detail: detail || "" }); }

    check("dom:table", !!document.querySelector("#tbody"));
    check("dom:chart", !!document.querySelector("#chart"));
    check("dom:pills", !!document.getElementById("pill-daemon"));
    check("bridge:ipc", typeof window.ipc !== "undefined" && typeof window.ipc.postMessage === "function");

    return api("ping").then(function (p) {
      check("api:ping", p && p.name === "chromium-mem-guard", p && p.version);
      return api("scan");
    }).then(function (r) {
      check("api:scan", r && typeof r.processCount === "number" && Array.isArray(r.rows),
        r ? r.processCount + " procs" : "no report");
      if (r) { applyReport(r); }
      check("render:table", document.querySelectorAll("#tbody tr").length === (r ? r.rows.length : 0),
        String(document.querySelectorAll("#tbody tr").length) + " rows");
      check("render:cards", $("c-procs").textContent === (r ? String(r.processCount) : "?"));
      check("render:chart", $("chart").width > 0, "canvas " + $("chart").width + "px");

      var failed = checks.filter(function (c) { return !c.ok; });
      var result = { ok: failed.length === 0, failed: failed.length, checks: checks };
      reportSelftest(result);
      return result;
    }).catch(function (e) {
      check("api:error", false, String(e && e.message));
      var failed = checks.filter(function (c) { return !c.ok; });
      var result = { ok: false, failed: failed.length, checks: checks };
      reportSelftest(result);
      return result;
    });
  };

  // Direct postMessage so the verdict lands even when the promise bridge is broken.
  function reportSelftest(result) {
    var payload = JSON.stringify({ id: ++seq, cmd: "selftest", args: result });
    try {
      if (window.ipc && window.ipc.postMessage) { window.ipc.postMessage(payload); return; }
    } catch (e) { /* fall through */ }
    console.error("selftest: " + JSON.stringify(result));
  }

  // ---- wiring -----------------------------------------------------------

  function wire() {
    $("b-scan").addEventListener("click", doScan);
    $("b-trim").addEventListener("click", function () { doTrimIdle(); });
    $("b-daemon").addEventListener("click", toggleDaemon);
    $("b-close").addEventListener("click", function () { $("drawer").hidden = true; });
    $("b-settings").addEventListener("click", openDrawer);
    $("b-cancel").addEventListener("click", function () { $("drawer").hidden = true; });
    $("b-save").addEventListener("click", saveDrawer);
    $("b-clear").addEventListener("click", function () {
      state.logLines = [];
      renderLog([]);
      api("clear_log").catch(function () {});
    });

    $("tbody").addEventListener("click", function (ev) {
      var btn = ev.target.closest("button[data-pid]");
      if (!btn) { return; }
      doTrimOne(parseInt(btn.getAttribute("data-pid"), 10));
    });

    var ths = document.querySelectorAll("th.sortable");
    for (var i = 0; i < ths.length; i++) {
      (function (th) {
        th.addEventListener("click", function () {
          var key = th.getAttribute("data-sort");
          if (state.sortKey === key) { state.sortDir *= -1; }
          else { state.sortKey = key; state.sortDir = key === "name" ? 1 : -1; }
          renderTable();
        });
      })(ths[i]);
    }

    window.addEventListener("resize", function () { renderChart(); });
  }

  function boot() {
    wire();
    return api("ping").then(function (p) {
      $("ver").textContent = "v" + (p.version || "?");
      return refreshStatus();
    }).then(function () {
      // Populate the process table with a read-only scan (never trims on launch).
      return api("scan");
    }).then(function (r) {
      applyReport(r);
      renderCards();
      return refreshLog();
    }).catch(function (e) { toast(e.message, true); });
  }

  setInterval(function () { refreshStatus(); }, 3000);
  setInterval(function () { refreshLog(); }, 4000);

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", function () { boot(); });
  } else {
    boot();
  }
})();
