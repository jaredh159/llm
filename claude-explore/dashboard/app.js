// Polls events.jsonl, parses, renders Chart.js charts + sidebar timeline.
// Pure static — no backend, no build step.

(() => {
  const $ = (sel) => document.querySelector(sel);
  const fileInput = $("#file-input");
  const pollInput = $("#poll-input");
  const reloadBtn = $("#reload-btn");

  // ?file= query param overrides default
  const params = new URLSearchParams(location.search);
  if (params.get("file")) fileInput.value = params.get("file");

  Chart.defaults.color = "#8a93a6";
  Chart.defaults.borderColor = "#2a3040";
  Chart.defaults.font.family =
    'ui-monospace, "JetBrains Mono", "SF Mono", Menlo, monospace';
  Chart.defaults.font.size = 11;
  Chart.defaults.animation = false;
  Chart.defaults.plugins.legend.position = "bottom";
  Chart.defaults.plugins.legend.labels.boxWidth = 12;

  const charts = {};
  let pollTimer = null;
  let lastBytes = 0;
  let lastFile = null;

  // ---------- chart factories ----------
  function makeLineChart(canvasId, opts = {}) {
    const ctx = document.getElementById(canvasId).getContext("2d");
    return new Chart(ctx, {
      type: "line",
      data: { datasets: [] },
      options: {
        responsive: true,
        maintainAspectRatio: false,
        parsing: false, // we pass {x, y}
        normalized: true,
        spanGaps: true,
        elements: {
          point: { radius: 0, hoverRadius: 4 },
          line: { tension: 0, borderWidth: 1.5 },
        },
        scales: {
          x: { type: "linear", title: { display: true, text: "step" } },
          y: opts.yScale === "log"
            ? { type: "logarithmic", title: { display: true, text: opts.yLabel || "" } }
            : { type: "linear", title: { display: true, text: opts.yLabel || "" } },
        },
        plugins: {
          tooltip: { mode: "index", intersect: false },
          ...opts.plugins,
        },
      },
    });
  }

  function ensureCharts() {
    if (charts.loss) return;
    charts.loss = makeLineChart("loss-chart", { yScale: "log", yLabel: "loss (nats)" });
    charts.gap = makeLineChart("gap-chart", { yLabel: "held_out − train_eval" });
    charts.gradnorm = makeLineChart("gradnorm-chart", { yLabel: "L2 norm" });
    charts.lr = makeLineChart("lr-chart", { yLabel: "lr" });
    charts.entropy = makeLineChart("entropy-chart", { yLabel: "mean entropy (nats)" });
    charts.ms = makeLineChart("ms-chart", { yLabel: "ms / step" });
  }

  // ---------- parsing ----------
  function parseJsonl(text) {
    const events = [];
    for (const line of text.split("\n")) {
      const t = line.trim();
      if (!t) continue;
      try { events.push(JSON.parse(t)); }
      catch { /* truncated tail line — skip */ }
    }
    return events;
  }

  // ---------- rendering ----------
  function fmtSeconds(s) {
    if (s == null) return "—";
    if (s < 60) return `${s.toFixed(1)}s`;
    if (s < 3600) return `${(s / 60).toFixed(1)}m`;
    if (s < 86400) return `${(s / 3600).toFixed(2)}h`;
    return `${(s / 86400).toFixed(2)}d`;
  }
  function fmtNum(n, digits = 4) {
    if (n == null || Number.isNaN(n)) return "—";
    if (Math.abs(n) >= 1000) return n.toFixed(0);
    return n.toFixed(digits);
  }
  function fmtBytes(b) {
    if (b == null) return "—";
    const units = ["B", "KB", "MB", "GB"];
    let i = 0;
    while (b >= 1024 && i < units.length - 1) { b /= 1024; i++; }
    return `${b.toFixed(1)} ${units[i]}`;
  }

  function determineStatus(events, lastEvent) {
    if (!events.length) return "unknown";
    if (events.some(e => e.event === "run_end")) return "completed";
    // No run_end — was the last event recent? We use elapsed_s as a
    // proxy: if (config.log_every * ms_per_step) * ~5 has passed since
    // the last event but no new event arrived between polls, it's dead.
    // We can't know wall clock vs. last event drift without a real
    // clock; we approximate by assuming "recent file mtime = alive".
    // The mtime check happens at fetch time below.
    return "running";
  }

  function renderSummary(events) {
    const runStart = events.find(e => e.event === "run_start");
    const lastTrain = [...events].reverse().find(e => e.event === "train_step");
    const lastEval = [...events].reverse().find(e => e.event === "eval");
    const lastEvent = events[events.length - 1];
    const runEnd = events.find(e => e.event === "run_end");

    if (!runStart) {
      $("#run-id").textContent = "no run_start event";
      return;
    }

    $("#run-id").textContent =
      `${runStart.run_id || ""} · commit ${runStart.git_commit || "?"}` +
      (runStart.git_dirty ? " (dirty)" : "");

    const statusEl = $("#run-status");
    let status = "running";
    if (runEnd) status = "completed";
    statusEl.className = `status status-${status}`;
    statusEl.textContent = status;

    const cfg = runStart.config || {};
    const stats = $("#summary-stats");
    const numSteps = cfg.num_steps;
    const currentStep = lastEvent?.step ?? 0;
    const pct = numSteps ? (100 * currentStep / numSteps) : null;
    const gap = lastEval
      ? (lastEval.held_out_eval_loss - lastEval.train_eval_loss)
      : null;

    const cells = [
      ["step", numSteps ? `${currentStep.toLocaleString()} / ${numSteps.toLocaleString()}` : currentStep.toLocaleString(),
        pct != null ? `${pct.toFixed(1)}%` : null],
      ["elapsed", fmtSeconds(lastEvent?.elapsed_s)],
      ["train loss", fmtNum(lastTrain?.loss)],
      ["train-eval", fmtNum(lastEval?.train_eval_loss)],
      ["held-out", fmtNum(lastEval?.held_out_eval_loss)],
      ["gap", fmtNum(gap), gap > 0.5 ? "bad" : (gap > 0.2 ? "warn" : "good")],
      ["lr", lastTrain?.lr != null ? lastTrain.lr.toExponential(2) : "—"],
      ["grad norm", fmtNum(lastTrain?.grad_norm), lastTrain?.grad_clipped ? "warn" : "good"],
      ["ms/step", fmtNum(lastTrain?.ms_per_step, 1)],
    ];
    stats.innerHTML = cells.map(([k, v, cls]) => `
      <div class="stat">
        <span class="stat-label">${k}</span>
        <span class="stat-value ${cls === "bad" ? "bad" : cls === "good" ? "good" : ""}">${v ?? "—"}</span>
      </div>
    `).join("");

    // config grid
    const grid = $("#config-grid");
    const items = [];
    for (const [k, v] of Object.entries(cfg)) items.push([k, v]);
    if (runStart.corpus) {
      items.push(["corpus.total_tokens", runStart.corpus.total_tokens]);
      items.push(["corpus.vocab_size", runStart.corpus.vocab_size]);
      items.push(["corpus.held_out", runStart.corpus.held_out_tokens]);
      items.push(["corpus.docs", (runStart.corpus.docs || []).length]);
    }
    grid.innerHTML = items.map(([k, v]) => `
      <div class="k">${k}</div>
      <div class="v">${typeof v === "number" ? (v % 1 === 0 ? v.toLocaleString() : v) : v}</div>
    `).join("");
  }

  function renderCharts(events) {
    ensureCharts();
    const trains = events.filter(e => e.event === "train_step");
    const evals = events.filter(e => e.event === "eval");
    const runStart = events.find(e => e.event === "run_start");
    const cfg = runStart?.config || {};
    const numLayers = cfg.num_layers || 0;

    // loss
    charts.loss.data.datasets = [
      {
        label: "train step loss",
        data: trains.map(e => ({ x: e.step, y: e.loss })),
        borderColor: "#6ea8ff",
        backgroundColor: "transparent",
      },
      {
        label: "train-eval",
        data: evals.map(e => ({ x: e.step, y: e.train_eval_loss })),
        borderColor: "#69d089",
        backgroundColor: "transparent",
      },
      {
        label: "held-out eval",
        data: evals.map(e => ({ x: e.step, y: e.held_out_eval_loss })),
        borderColor: "#ffb86b",
        backgroundColor: "transparent",
      },
    ];
    charts.loss.update();

    // gap
    charts.gap.data.datasets = [{
      label: "held_out − train_eval",
      data: evals.map(e => ({ x: e.step, y: e.held_out_eval_loss - e.train_eval_loss })),
      borderColor: "#b58cff",
      backgroundColor: "rgba(181,140,255,0.1)",
      fill: true,
    }];
    charts.gap.update();

    // grad norm with clip threshold
    const clip = cfg.grad_clip;
    const gnDatasets = [{
      label: "grad norm",
      data: trains.map(e => ({ x: e.step, y: e.grad_norm })),
      borderColor: "#ff6b6b",
      backgroundColor: "transparent",
    }];
    if (clip != null && trains.length) {
      gnDatasets.push({
        label: `clip = ${clip}`,
        data: [
          { x: trains[0].step, y: clip },
          { x: trains[trains.length - 1].step, y: clip },
        ],
        borderColor: "#8a93a6",
        borderDash: [6, 4],
        backgroundColor: "transparent",
      });
    }
    charts.gradnorm.data.datasets = gnDatasets;
    charts.gradnorm.update();

    // lr
    charts.lr.data.datasets = [{
      label: "lr",
      data: trains.map(e => ({ x: e.step, y: e.lr })),
      borderColor: "#f5c542",
      backgroundColor: "transparent",
    }];
    charts.lr.update();

    // entropy per layer
    const palette = ["#6ea8ff", "#69d089", "#ffb86b", "#b58cff", "#ff6b6b", "#f5c542", "#5fd0d0", "#d06ec5"];
    const entropyDatasets = [];
    for (let layer = 0; layer < numLayers; layer++) {
      entropyDatasets.push({
        label: `L${layer}`,
        data: evals.map(e => ({
          x: e.step,
          y: (e.attention_entropy_per_layer || [])[layer],
        })),
        borderColor: palette[layer % palette.length],
        backgroundColor: "transparent",
      });
    }
    charts.entropy.data.datasets = entropyDatasets;
    charts.entropy.update();

    // ms/step
    charts.ms.data.datasets = [{
      label: "ms/step",
      data: trains.map(e => ({ x: e.step, y: e.ms_per_step })),
      borderColor: "#5fd0d0",
      backgroundColor: "transparent",
    }];
    charts.ms.update();
  }

  function renderTimeline(events) {
    const items = events.filter(e =>
      e.event === "checkpoint" ||
      e.event === "sample" ||
      e.event === "note" ||
      e.event === "run_end"
    ).reverse();
    const list = $("#timeline-list");
    list.innerHTML = items.map(e => {
      const head = `<div class="ev-head">
        <span class="ev-type">${e.event}</span>
        <span>step ${e.step ?? "—"} · ${fmtSeconds(e.elapsed_s)}</span>
      </div>`;
      let body = "";
      if (e.event === "checkpoint") {
        body = `<div class="ev-body">${e.path} · ${fmtBytes(e.size_bytes)}</div>`;
      } else if (e.event === "sample") {
        const promptEsc = (e.prompt || "").replaceAll("<", "&lt;");
        const compEsc = (e.completion || "").replaceAll("<", "&lt;");
        body = `<div class="ev-body">${promptEsc}</div>
          <div class="ev-body completion">${compEsc}</div>`;
      } else if (e.event === "note") {
        body = `<div class="ev-body">${(e.text || "").replaceAll("<", "&lt;")}</div>`;
      } else if (e.event === "run_end") {
        body = `<div class="ev-body">reason: ${e.reason}\n` +
               `final train: ${fmtNum(e.final_train_loss)}\n` +
               `final held-out: ${fmtNum(e.final_held_out_eval_loss)}\n` +
               `avg ms/step: ${fmtNum(e.ms_per_step_avg, 1)}</div>`;
      }
      return `<li class="${e.event}">${head}${body}</li>`;
    }).join("") || `<li class="muted" style="border-left-color:transparent">no events yet</li>`;
  }

  // ---------- fetch + drive ----------
  async function refresh() {
    const file = fileInput.value.trim();
    if (!file) return;
    try {
      const res = await fetch(file + "?_=" + Date.now()); // bust cache
      if (!res.ok) {
        $("#run-id").textContent = `fetch ${res.status} — ${file}`;
        $("#run-status").className = "status status-died";
        $("#run-status").textContent = "no file";
        return;
      }
      const text = await res.text();
      if (file === lastFile && text.length === lastBytes) return; // no change
      lastFile = file;
      lastBytes = text.length;
      const events = parseJsonl(text);
      renderSummary(events);
      renderCharts(events);
      renderTimeline(events);
    } catch (err) {
      console.error(err);
      $("#run-id").textContent = `fetch error: ${err.message}`;
      $("#run-status").className = "status status-died";
      $("#run-status").textContent = "error";
    }
  }

  function setupPolling() {
    if (pollTimer) { clearInterval(pollTimer); pollTimer = null; }
    const ms = parseInt(pollInput.value, 10);
    if (ms > 0) pollTimer = setInterval(refresh, ms);
  }

  reloadBtn.addEventListener("click", refresh);
  pollInput.addEventListener("change", setupPolling);
  fileInput.addEventListener("change", () => { lastBytes = 0; refresh(); });

  refresh();
  setupPolling();
})();
