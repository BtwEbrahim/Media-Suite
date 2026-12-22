// Access Tauri v2 global APIs (requires app.withGlobalTauri = true in tauri.conf.json)
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

// Map of job_id -> DOM element references for in-place channel updates
const jobRows = new Map();

// Number of VU-meter LED segments per tape-deck channel
const VU_SEGMENTS = 24;

// Terminal job states where cancel should be disabled
const TERMINAL_STATES = new Set([
  "completed",
  "failed",
  "cancelled",
  "canceled",
  "done",
  "error",
]);

/**
 * Switch active console tabs and trigger CSS fade-in.
 */
function setupTabs() {
  const buttons = document.querySelectorAll(".nav-btn");
  const panels = document.querySelectorAll(".tab-panel");

  buttons.forEach((btn) => {
    btn.addEventListener("click", () => {
      const target = btn.dataset.tab;
      buttons.forEach((b) => b.classList.toggle("active", b === btn));
      panels.forEach((p) => {
        const isTarget = p.id === `tab-${target}`;
        p.classList.remove("active");
        if (isTarget) {
          // Force reflow so tabFadeIn replays cleanly
          void p.offsetWidth;
          p.classList.add("active");
        }
      });
    });
  });
}

/**
 * Format a structured JobError ({code, message, stderr_tail}) or fallback safely.
 */
function formatJobError(error) {
  if (!error) return null;
  if (typeof error === "object") {
    const code = error.code != null ? String(error.code) : "ERR";
    const message = error.message != null ? String(error.message) : "Unknown error";
    const stderrTail = error.stderr_tail != null ? String(error.stderr_tail) : "";
    return { code, message, stderrTail };
  }
  return { code: "ERR", message: String(error), stderrTail: "" };
}

/**
 * Render structured error fields into a job row using textContent only.
 */
function renderJobError(errorEl, rawError) {
  const parsed = formatJobError(rawError);
  errorEl.replaceChildren();

  if (!parsed) {
    errorEl.classList.add("hidden");
    return;
  }

  const head = document.createElement("div");
  head.textContent = `[${parsed.code}] ${parsed.message}`;
  errorEl.appendChild(head);

  if (parsed.stderrTail) {
    const stderr = document.createElement("pre");
    stderr.className = "job-error-stderr";
    stderr.textContent = parsed.stderrTail;
    errorEl.appendChild(stderr);
  }

  errorEl.classList.remove("hidden");
}

/**
 * Create a tape-deck job channel row using textContent only.
 */
function createJobRow(jobId) {
  const emptyMsg = document.getElementById("jobs-empty");
  if (emptyMsg) emptyMsg.classList.add("hidden");

  const row = document.createElement("div");
  row.className = "job-row";
  row.dataset.state = "queued";

  const header = document.createElement("div");
  header.className = "job-header";

  const left = document.createElement("div");
  left.style.display = "flex";
  left.style.alignItems = "center";
  left.style.gap = "10px";

  const idEl = document.createElement("span");
  idEl.className = "job-id";
  idEl.textContent = jobId;

  const stateEl = document.createElement("span");
  stateEl.className = "job-state";
  stateEl.textContent = "queued";

  left.append(idEl, stateEl);

  const errorEl = document.createElement("div");
  errorEl.className = "job-error hidden";

  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "btn-cancel";
  cancelBtn.textContent = "Cancel";
  cancelBtn.addEventListener("click", async () => {
    cancelBtn.disabled = true;
    try {
      await invoke("job_cancel", { jobId });
    } catch (err) {
      renderJobError(errorEl, err);
      cancelBtn.disabled = false;
    }
  });

  header.append(left, cancelBtn);

  const messageEl = document.createElement("div");
  messageEl.className = "job-message";

  const progressWrap = document.createElement("div");
  progressWrap.className = "progress-wrap";

  const spinnerEl = document.createElement("div");
  spinnerEl.className = "spinner";

  const meterEl = document.createElement("div");
  meterEl.className = "vu-meter";
  meterEl.setAttribute("role", "progressbar");
  meterEl.setAttribute("aria-valuemin", "0");
  meterEl.setAttribute("aria-valuemax", "100");

  const segments = [];
  for (let i = 0; i < VU_SEGMENTS; i += 1) {
    const seg = document.createElement("span");
    seg.className = "vu-seg";
    meterEl.appendChild(seg);
    segments.push(seg);
  }

  const percentEl = document.createElement("span");
  percentEl.className = "job-id";

  progressWrap.append(spinnerEl, meterEl, percentEl);

  row.append(header, messageEl, progressWrap, errorEl);
  document.getElementById("jobs-list").prepend(row);

  const refs = {
    row,
    stateEl,
    messageEl,
    spinnerEl,
    meterEl,
    segments,
    percentEl,
    errorEl,
    cancelBtn,
  };
  jobRows.set(jobId, refs);
  return refs;
}

/**
 * Light VU-meter segments up to `pct` (0..100).
 */
function updateVuMeter(refs, pct, isCompleted) {
  const litCount = Math.round((pct / 100) * VU_SEGMENTS);
  refs.meterEl.setAttribute("aria-valuenow", String(Math.round(pct)));

  refs.segments.forEach((seg, idx) => {
    seg.className = "vu-seg";
    if (idx < litCount) {
      if (isCompleted) {
        seg.classList.add("lit-teal");
      } else if (idx >= VU_SEGMENTS - 3) {
        seg.classList.add("lit-hot");
      } else {
        seg.classList.add("lit-amber");
      }
    }
  });
}

/**
 * Update a job row from a 'job://update' event payload.
 */
function handleJobUpdate(payload) {
  if (!payload || !payload.job_id) return;
  const jobId = String(payload.job_id);
  const refs = jobRows.get(jobId) || createJobRow(jobId);

  const state = payload.state ? String(payload.state) : "unknown";
  const stateLower = state.toLowerCase();
  const isTerminal = TERMINAL_STATES.has(stateLower);
  const isCompleted = stateLower === "completed" || stateLower === "done";

  refs.row.dataset.state = stateLower;
  refs.stateEl.textContent = state;
  refs.messageEl.textContent = payload.message ? String(payload.message) : "";

  if (payload.percent === null || payload.percent === undefined) {
    refs.spinnerEl.classList.toggle("hidden", isTerminal);
    refs.meterEl.classList.add("hidden");
    refs.percentEl.textContent = "";
  } else {
    const pct = Math.max(0, Math.min(100, Number(payload.percent)));
    refs.spinnerEl.classList.add("hidden");
    refs.meterEl.classList.remove("hidden");
    updateVuMeter(refs, pct, isCompleted);
    refs.percentEl.textContent = `${Math.round(pct)}%`;
  }

  renderJobError(refs.errorEl, payload.error);
  refs.cancelBtn.disabled = isTerminal;
}

/**
 * Handle Pandoc conversion form submission.
 */
function setupPandocForm() {
  const form = document.getElementById("pandoc-form");
  const statusEl = document.getElementById("submit-status");

  form.addEventListener("submit", async (event) => {
    event.preventDefault();

    const input = document.getElementById("input-path").value.trim();
    const output = document.getElementById("output-path").value.trim();
    const to = document.getElementById("output-format").value;

    statusEl.textContent = "Submitting…";

    try {
      await invoke("job_submit", {
        module: "pandoc",
        action: "convert",
        params: { input, output, to },
      });
      statusEl.textContent = "Submitted.";
    } catch (err) {
      const parsed = formatJobError(err);
      statusEl.textContent = `Error [${parsed.code}]: ${parsed.message}`;
    }
  });
}

function setupFfmpegForm() {
  const form = document.getElementById("ffmpeg-form");
  const statusEl = document.getElementById("ffmpeg-submit-status");
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const input = document.getElementById("ffmpeg-input-path").value.trim();
    const output = document.getElementById("ffmpeg-output-path").value.trim();
    statusEl.textContent = "Submitting…";
    try {
      await invoke("job_submit", { module: "ffmpeg", action: "convert", params: { input, output, preset: document.getElementById("ffmpeg-preset").value } });
      statusEl.textContent = "Submitted.";
    } catch (err) {
      const e = formatJobError(err);
      statusEl.textContent = `Error [${e.code}]: ${e.message}`;
    }
  });
}

window.addEventListener("DOMContentLoaded", async () => {
  setupTabs();
  setupPandocForm();
  setupFfmpegForm();

  await listen("job://update", (event) => {
    handleJobUpdate(event.payload);
  });
});
