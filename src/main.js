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
          void p.offsetWidth;
          p.classList.add("active");
        }
      });
    });
  });
}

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

  const argvEl = document.createElement("pre");
  argvEl.className = "job-error-stderr hidden";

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

  row.append(header, messageEl, argvEl, progressWrap, errorEl);
  document.getElementById("jobs-list").prepend(row);

  const refs = {
    row,
    stateEl,
    messageEl,
    argvEl,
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

  if (Array.isArray(payload.argv) && payload.argv.length > 0) {
    refs.argvEl.textContent = JSON.stringify(["ffmpeg", ...payload.argv]);
    refs.argvEl.classList.remove("hidden");
  }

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

function buildPreviewArgv() {
  const modeEl = document.getElementById("ffmpeg-mode");
  const mode = modeEl ? modeEl.value : "preset";

  if (mode === "advanced") {
    const inputs = (document.getElementById("ffmpeg-adv-inputs")?.value || "")
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean);
    const optionsRaw = document.getElementById("ffmpeg-adv-options")?.value || "";
    const outputDir = (document.getElementById("ffmpeg-adv-output-dir")?.value || "").trim();
    const outputPattern = (document.getElementById("ffmpeg-adv-output-pattern")?.value || "").trim();
    const sep = outputDir.endsWith("/") || outputDir.endsWith("\\") ? "" : "/";
    const out = outputDir && outputPattern ? `${outputDir}${sep}${outputPattern}` : outputPattern;

    const argv = ["ffmpeg", "-nostdin", "-n"];
    for (const inp of inputs) {
      argv.push("-i", inp);
    }
    if (optionsRaw.trim()) {
      argv.push(optionsRaw.trim());
    }
    argv.push("-progress", "pipe:1", "-nostats");
    if (out) argv.push(out);
    return argv;
  }

  const input = document.getElementById("ffmpeg-input-path").value.trim();
  const output = document.getElementById("ffmpeg-output-path").value.trim();
  const preset = document.getElementById("ffmpeg-preset").value;
  const fps = document.getElementById("ffmpeg-fps").value;
  const aspect = document.getElementById("ffmpeg-aspect").value;
  const aspectMode = document.getElementById("ffmpeg-aspect-mode").value;
  const gifStart = document.getElementById("ffmpeg-gif-start").value;
  const gifDuration = document.getElementById("ffmpeg-gif-duration").value;
  const gifFps = document.getElementById("ffmpeg-gif-fps").value;
  const gifWidth = document.getElementById("ffmpeg-gif-width").value;

  const argv = ["ffmpeg", "-nostdin", "-n"];
  if (preset === "gif_palette") {
    argv.push("-ss", String(gifStart), "-t", String(gifDuration));
  }
  argv.push("-i", input);
  if (preset === "gif_palette") {
    argv.push(
      "-filter_complex",
      `fps=${gifFps},scale=${gifWidth}:-1:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse`
    );
  } else if (["mp4_h264", "mp4_h265", "webm_vp9_opus", "mkv_ffv1_flac"].includes(preset)) {
    const stages = [];
    if (aspect !== "original") {
      stages.push(`${aspectMode}=${aspect}`);
    }
    stages.push("crop=trunc(iw/2)*2:trunc(ih/2)*2");
    if (fps !== "original") stages.push(`fps=${fps}`);
    argv.push("-vf", stages.join(","));
  }
  argv.push("-progress", "pipe:1", "-nostats", output);
  return argv;
}

function setupPresetFields() {
  const el = (id) => document.getElementById(`ffmpeg-${id}`);
  if (!el("preset")) return;

  const show = (id, on) => {
    const field = el(id)?.closest(".field");
    if (field) field.style.display = on ? "" : "none";
  };

  const videoPresets = new Set(["mp4_h264", "mp4_h265", "webm_vp9_opus", "mkv_ffv1_flac"]);
  const extensions = {
    mp4_h264: "mp4",
    mp4_h265: "mp4",
    webm_vp9_opus: "webm",
    mkv_remux: "mkv",
    mkv_flac_audio: "mkv",
    mkv_ffv1_flac: "mkv",
    gif_palette: "gif",
    audio_mp3: "mp3",
    audio_flac: "flac",
    audio_wav: "wav",
  };
  const defaults = {
    fps: "original",
    aspect: "original",
    "aspect-mode": "pad",
    "gif-start": "0",
    "gif-duration": "10",
    "gif-fps": "15",
    "gif-width": "480",
  };

  const update = () => {
    const mode = el("mode")?.value || "preset";
    const isAdvanced = mode === "advanced";

    document.querySelectorAll('#ffmpeg-form .field[data-mode="advanced"]').forEach((field) => {
      field.style.display = isAdvanced ? "" : "none";
      field.querySelectorAll("input, textarea").forEach((inp) => {
        inp.required = isAdvanced && inp.id !== "ffmpeg-adv-options";
      });
    });

    document.querySelectorAll('#ffmpeg-form .field[data-mode="preset"]').forEach((field) => {
      const inp = field.querySelector("input, select");
      if (inp && (inp.id === "ffmpeg-input-path" || inp.id === "ffmpeg-output-path" || inp.id === "ffmpeg-preset")) {
        inp.required = !isAdvanced;
      }
      if (isAdvanced) {
        field.style.display = "none";
      }
    });

    if (!isAdvanced) {
      const preset = el("preset").value;
      const isVideo = videoPresets.has(preset);
      const isGif = preset === "gif_palette";

      show("input-path", true);
      show("output-path", true);
      show("preset", true);

      if (!isVideo) {
        el("fps").value = defaults.fps;
        el("aspect").value = defaults.aspect;
      }

      const showAspectMode = isVideo && el("aspect").value !== "original";
      if (!showAspectMode) {
        el("aspect-mode").value = defaults["aspect-mode"];
      }

      show("fps", isVideo);
      show("aspect", isVideo);
      show("aspect-mode", showAspectMode);

      ["gif-start", "gif-duration", "gif-fps", "gif-width"].forEach((id) => {
        if (!isGif) {
          el(id).value = defaults[id];
        }
        show(id, isGif);
      });
    }

    const preview = document.getElementById("ffmpeg-argv-preview");
    if (preview) {
      preview.textContent = JSON.stringify(buildPreviewArgv());
    }
  };

  el("mode")?.addEventListener("change", update);
  el("preset").addEventListener("change", () => {
    const out = el("output-path");
    const ext = extensions[el("preset").value];
    if (ext && out.value) {
      out.value = out.value.replace(/\.[^./\\]*$/, `.${ext}`);
    }
    update();
  });
  el("aspect").addEventListener("change", update);
  document.querySelectorAll("#ffmpeg-form input, #ffmpeg-form textarea, #ffmpeg-form select").forEach((node) => {
    node.addEventListener("input", () => {
      const preview = document.getElementById("ffmpeg-argv-preview");
      if (preview) preview.textContent = JSON.stringify(buildPreviewArgv());
    });
  });

  update();
}

function setupFfmpegForm() {
  const form = document.getElementById("ffmpeg-form");
  const statusEl = document.getElementById("ffmpeg-submit-status");
  if (!form || !statusEl) return;

  form.addEventListener("submit", async (event) => {
    event.preventDefault();

    const mode = document.getElementById("ffmpeg-mode")?.value || "preset";
    statusEl.textContent = "Submitting…";

    try {
      if (mode === "advanced") {
        const inputs = (document.getElementById("ffmpeg-adv-inputs")?.value || "")
          .split(/\r?\n/)
          .map((s) => s.trim())
          .filter(Boolean);
        const options = document.getElementById("ffmpeg-adv-options")?.value || "";
        const output_dir = (document.getElementById("ffmpeg-adv-output-dir")?.value || "").trim();
        const output_pattern = (document.getElementById("ffmpeg-adv-output-pattern")?.value || "").trim();

        await invoke("job_submit", {
          module: "ffmpeg",
          action: "convert",
          params: {
            mode: "advanced",
            inputs,
            options,
            output_dir,
            output_pattern,
          },
        });
      } else {
        const input = document.getElementById("ffmpeg-input-path").value.trim();
        const output = document.getElementById("ffmpeg-output-path").value.trim();
        const preset = document.getElementById("ffmpeg-preset").value;
        const fps = document.getElementById("ffmpeg-fps").value;
        const aspect = document.getElementById("ffmpeg-aspect").value;
        const aspect_mode = document.getElementById("ffmpeg-aspect-mode").value;
        const gif_start = Number(document.getElementById("ffmpeg-gif-start").value);
        const gif_duration = Number(document.getElementById("ffmpeg-gif-duration").value);
        const gif_fps = Number(document.getElementById("ffmpeg-gif-fps").value);
        const gif_width = Number(document.getElementById("ffmpeg-gif-width").value);

        await invoke("job_submit", {
          module: "ffmpeg",
          action: "convert",
          params: {
            mode: "preset",
            input,
            output,
            preset,
            fps,
            aspect,
            aspect_mode,
            gif_start,
            gif_duration,
            gif_fps,
            gif_width,
          },
        });
      }
      statusEl.textContent = "Submitted.";
    } catch (err) {
      const parsed = formatJobError(err);
      statusEl.textContent = `Error [${parsed.code}]: ${parsed.message}`;
    }
  });
}

window.addEventListener("DOMContentLoaded", async () => {
  setupTabs();
  setupPandocForm();
  setupPresetFields();
  setupFfmpegForm();

  await listen("job://update", (event) => {
    handleJobUpdate(event.payload);
  });
});
