"use strict";

/* ---- the program behind the page (MainWindow.cs) ---- */

const waiting = new Map();
let lastRequest = 0;
/** Runs a command in the program. `files` are dropped ones, whose location only the program may see. */
function invoke(command, args = {}, files = []) {
  return new Promise((resolve, reject) => {
    const id = ++lastRequest;
    waiting.set(id, { resolve, reject });
    chrome.webview.postMessageWithAdditionalObjects({ id, command, args }, files);
  });
}
chrome.webview.addEventListener("message", ({ data }) => {
  const { resolve, reject } = waiting.get(data.id);
  waiting.delete(data.id);
  if ("error" in data) reject(data.error);
  else resolve(data.result);
});

const $ = (id) => document.getElementById(id);
const color = (name) => getComputedStyle(document.documentElement).getPropertyValue(name).trim();

const ALL = "\0all";
const FAVORITES = "\0favorites";
let sounds = [];
let settings = {};
let filter = ALL;
let connected = false;
let playing = new Map();
const pads = new Map();

/* ---- helpers ---- */

let toastTimer;
function toast(message) {
  $("toast").textContent = message;
  $("toast").hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => ($("toast").hidden = true), 3000 + message.length * 40);
}

function showError(id, message) {
  $(id).textContent = message || "";
  $(id).hidden = !message;
}

async function attempt(command, args, files) {
  try {
    return await invoke(command, args, files);
  } catch (error) {
    toast(String(error));
  }
}

const fold = (text) => text.toLocaleLowerCase("tr");

function duration(seconds) {
  const whole = Math.max(1, Math.round(seconds));
  return `${Math.floor(whole / 60)}:${String(whole % 60).padStart(2, "0")}`;
}

function keyLabel(keys) {
  return keys ? keys.replace(/Key(?=[A-Z]$)|Digit(?=\d$)/, "").replace("Numpad", "Num ").replaceAll("+", " + ") : "";
}

/* ---- pads ---- */

function drawWave(pad, progress) {
  const { canvas, sound } = pad;
  const ratio = devicePixelRatio || 1;
  const width = Math.round(canvas.clientWidth * ratio);
  const height = Math.round(canvas.clientHeight * ratio);
  if (!width) return;
  if (canvas.width !== width || canvas.height !== height) Object.assign(canvas, { width, height });
  const context = canvas.getContext("2d");
  context.clearRect(0, 0, width, height);
  const count = sound.peaks.length || 1;
  const slot = width / count;
  sound.peaks.forEach((peak, i) => {
    const bar = Math.max(2 * ratio, (peak / 255) * height);
    context.fillStyle = progress !== undefined && i / count <= progress ? pad.lit : pad.dim;
    context.fillRect(i * slot, (height - bar) / 2, Math.max(1, slot - ratio), bar);
  });
}

function icon(path) {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  const shape = document.createElementNS("http://www.w3.org/2000/svg", "path");
  shape.setAttribute("d", path);
  shape.setAttribute("fill", "currentColor");
  svg.append(shape);
  return svg;
}

const DOTS = "M5 10a2 2 0 1 0 0 4 2 2 0 0 0 0-4Zm7 0a2 2 0 1 0 0 4 2 2 0 0 0 0-4Zm7 0a2 2 0 1 0 0 4 2 2 0 0 0 0-4Z";

function createPad(sound) {
  const root = document.createElement("div");
  root.className = "pad";
  const play = document.createElement("button");
  play.type = "button";
  play.className = "play";
  play.setAttribute("aria-pressed", "false");
  const name = document.createElement("b");
  name.textContent = sound.name;
  const canvas = document.createElement("canvas");
  canvas.setAttribute("aria-hidden", "true");
  const info = document.createElement("small");
  const length = document.createElement("span");
  length.textContent = duration(sound.seconds);
  const keys = document.createElement("span");
  keys.textContent = keyLabel(sound.hotkey);
  info.append(length, keys);
  play.append(name, canvas, info);
  play.addEventListener("click", () => attempt("toggle", { id: sound.id }));

  const edit = document.createElement("button");
  edit.type = "button";
  edit.className = "edit";
  edit.setAttribute("aria-label", `${sound.name} sesini düzenle`);
  edit.append(icon(DOTS));
  edit.addEventListener("click", () => openEditor(sound));
  root.append(play, edit);
  return { root, play, canvas, sound, dim: color("--soft"), lit: color("--amber") };
}

function matches(sound) {
  if (filter === FAVORITES && !sound.favorite) return false;
  if (filter !== ALL && filter !== FAVORITES && sound.category !== filter) return false;
  return fold(sound.name).includes(fold($("search").value.trim()));
}

function renderPads() {
  pads.clear();
  const visible = sounds.filter(matches);
  $("pads").replaceChildren(
    ...visible.map((sound) => {
      const pad = createPad(sound);
      pads.set(sound.id, pad);
      return pad.root;
    }),
  );
  pads.forEach((pad, id) => drawWave(pad, playing.get(id)));
  $("empty").hidden = visible.length > 0;
  $("empty-title").textContent = sounds.length ? "Eşleşen ses yok" : "İlk sesini ekle";
  $("empty-text").textContent = sounds.length
    ? "Aramayı değiştir ya da başka bir kategori seç."
    : "MP3, OGG, WAV, M4A gibi ses dosyalarını ya da videoları bu pencereye sürükle.";
  $("empty-add").hidden = sounds.length > 0;
}

function renderFilters() {
  const categories = [...new Set(sounds.map((s) => s.category).filter(Boolean))].sort((a, b) => a.localeCompare(b, "tr"));
  if (filter !== ALL && filter !== FAVORITES && !categories.includes(filter)) filter = ALL;
  const entries = [[ALL, "Tümü"], [FAVORITES, "Favoriler"], ...categories.map((c) => [c, c])];
  $("filters").replaceChildren(
    ...entries.map(([value, label]) => {
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = label;
      button.setAttribute("aria-pressed", String(filter === value));
      button.addEventListener("click", () => {
        filter = value;
        [...$("filters").children].forEach((b) => b.setAttribute("aria-pressed", String(b === button)));
        renderPads();
      });
      return button;
    }),
  );
  $("filters").hidden = sounds.length === 0;
  $("categories").replaceChildren(...categories.map((c) => new Option(c, c)));
}

async function refresh() {
  const state = await attempt("snapshot");
  if (!state) return;
  ({ sounds, settings } = state);
  renderFilters();
  renderPads();
}

/* ---- adding sounds ---- */

async function importSounds(paths, files = []) {
  if (!paths?.length && !files.length) return;
  $("add").disabled = $("empty-add").disabled = true;
  toast("Sesler ekleniyor");
  const result = await attempt("import", { paths }, files);
  $("add").disabled = $("empty-add").disabled = false;
  if (!result) return;
  const lines = result.added ? [`${result.added} ses eklendi`] : [];
  toast([...lines, ...result.errors.slice(0, 5)].join("\n"));
  await refresh();
}

const pick = async () => importSounds(await attempt("pick_files"));
$("add").addEventListener("click", pick);
$("empty-add").addEventListener("click", pick);
// Without preventDefault the browser would open the file instead.
addEventListener("dragover", (event) => {
  event.preventDefault();
  $("drop").hidden = !event.dataTransfer.types.includes("Files");
});
addEventListener("dragleave", (event) => {
  if (!event.relatedTarget) $("drop").hidden = true;
});
addEventListener("drop", (event) => {
  event.preventDefault();
  $("drop").hidden = true;
  importSounds([], [...event.dataTransfer.files]);
});
$("search").addEventListener("input", renderPads);

/* ---- mixer ---- */

let saveTimer;
function saveSettings(delay = 0) {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => attempt("set_settings", { settings }), delay);
}

const sliders = { send: "sendVolume", monitor: "monitorVolume", mic: "micVolume" };

function renderSettings() {
  for (const [id, key] of Object.entries(sliders)) {
    $(id).value = Math.round(settings[key] * 100);
    $(`${id}-value`).textContent = `%${$(id).value}`;
  }
  $("duck").checked = settings.duck;
  $("alone").checked = settings.oneAtATime;
  $("stop-key").textContent = keyLabel(settings.stopHotkey) || "Atamak için tıkla";
}

for (const [id, key] of Object.entries(sliders)) {
  $(id).addEventListener("input", () => {
    settings[key] = $(id).value / 100;
    $(`${id}-value`).textContent = `%${$(id).value}`;
    saveSettings(60);
  });
}
$("duck").addEventListener("change", () => {
  settings.duck = $("duck").checked;
  saveSettings();
});
$("alone").addEventListener("change", () => {
  settings.oneAtATime = $("alone").checked;
  saveSettings();
});
$("output").addEventListener("change", () => {
  settings.outputDevice = $("output").value || null;
  saveSettings();
});
$("stop").addEventListener("click", () => attempt("stop_all"));

async function loadOutputs() {
  const devices = (await attempt("outputs")) ?? [];
  $("output").replaceChildren(new Option("Windows varsayılanı", ""), ...devices.map((d) => new Option(d.name, d.id)));
  $("output").value = settings.outputDevice ?? "";
  if ($("output").selectedIndex < 0) $("output").selectedIndex = 0;
}

/* ---- shortcuts ---- */

/** Turns `button` into a recorder: click, then press keys. Backspace clears, Escape cancels. */
function recorder(button, onKeys) {
  let previous = "";
  const finish = (label) => {
    button.classList.remove("waiting");
    button.textContent = label;
  };
  button.addEventListener("click", () => {
    if (button.classList.contains("waiting")) return;
    previous = button.textContent;
    button.classList.add("waiting");
    button.textContent = "Tuşlara bas (silmek için Backspace)";
  });
  button.addEventListener("blur", () => button.classList.contains("waiting") && finish(previous));
  button.addEventListener("keydown", (event) => {
    if (!button.classList.contains("waiting")) return;
    event.preventDefault();
    event.stopPropagation();
    if (["Control", "Shift", "Alt", "AltGraph", "Meta"].includes(event.key)) return;
    if (event.key === "Escape") return finish(previous);
    if (event.key === "Backspace") {
      finish("Atamak için tıkla");
      return onKeys(null);
    }
    const modifiers = [event.ctrlKey && "Ctrl", event.altKey && "Alt", event.shiftKey && "Shift"].filter(Boolean);
    // A bare letter would stop working in every other program.
    if (!modifiers.length && !/^(F\d+|Numpad.+)$/.test(event.code)) {
      button.textContent = "Ctrl, Alt ya da Shift ile birlikte bas";
      return;
    }
    const keys = [...modifiers, event.code].join("+");
    finish(keyLabel(keys));
    onKeys(keys);
  });
}

recorder($("stop-key"), async (keys) => {
  const old = settings.stopHotkey;
  settings.stopHotkey = keys;
  try {
    await invoke("set_settings", { settings });
  } catch (error) {
    toast(String(error));
    if (!String(error).startsWith("Kaydedildi")) settings.stopHotkey = old;
  }
  renderSettings();
});

/* ---- editor ---- */

let editing;
let armed = false;

function disarm() {
  armed = false;
  $("edit-delete").textContent = "Sesi sil";
}

function openEditor(sound) {
  editing = structuredClone(sound);
  $("edit-name").value = sound.name;
  $("edit-category").value = sound.category;
  $("edit-volume").value = Math.round(sound.volume * 100);
  $("edit-volume-value").textContent = `%${$("edit-volume").value}`;
  $("edit-key").textContent = keyLabel(sound.hotkey) || "Atamak için tıkla";
  $("edit-favorite").checked = sound.favorite;
  showError("edit-error");
  disarm();
  $("editor").showModal();
}

recorder($("edit-key"), (keys) => (editing.hotkey = keys));
$("edit-volume").addEventListener("input", () => {
  $("edit-volume-value").textContent = `%${$("edit-volume").value}`;
});
$("edit-preview").addEventListener("click", () => {
  attempt("preview", { id: editing.id, volume: $("edit-volume").value / 100 });
});
$("edit-delete").addEventListener("click", async () => {
  if (!armed) {
    armed = true;
    $("edit-delete").textContent = "Silmek için tekrar tıkla";
    return;
  }
  await attempt("remove_sound", { id: editing.id });
  $("editor").close();
  toast(`“${editing.name}” silindi`);
  await refresh();
});
$("edit-delete").addEventListener("blur", disarm);
$("editor").querySelector("form").addEventListener("submit", async (event) => {
  if (event.submitter?.value === "cancel") return;
  event.preventDefault();
  Object.assign(editing, {
    name: $("edit-name").value,
    category: $("edit-category").value,
    volume: $("edit-volume").value / 100,
    favorite: $("edit-favorite").checked,
  });
  try {
    await invoke("update_sound", { sound: editing });
  } catch (error) {
    if (!String(error).startsWith("Kaydedildi")) return showError("edit-error", String(error));
    toast(String(error));
  }
  $("editor").close();
  await refresh();
});

/* ---- microphone connection ---- */

async function loadMicrophones() {
  const list = (await attempt("microphones")) ?? [];
  connected = list.some((m) => m.installed);
  $("connect-mic").replaceChildren(
    ...list.map((m) => new Option(`${m.name}${m.installed ? " (bağlı)" : m.isDefault ? " (varsayılan)" : ""}`, m.id)),
  );
  const preferred = list.find((m) => m.installed) ?? list.find((m) => m.isDefault);
  if (preferred) $("connect-mic").value = preferred.id;
  $("connect-remove").hidden = !connected;
  $("connect-go").disabled = !list.length;
  if (!list.length) showError("connect-error", "Takılı mikrofon bulunamadı.");
}

function renderLink(live) {
  const state = live ? "live" : connected ? "ready" : "off";
  if ($("link").dataset.state === state && $("link-title").textContent) return;
  $("link").dataset.state = state;
  const [title, text, action] = {
    off: ["Mikrofon bağlı değil", "Sesleri şimdilik yalnızca sen duyarsın.", "Mikrofonu bağla"],
    ready: ["Mikrofon bağlı", "Discord ya da WhatsApp mikrofonu açınca sesler gider.", "Bağlantı ayarları"],
    live: ["Karşı taraf duyuyor", "Bir uygulama mikrofonunu kullanıyor.", "Bağlantı ayarları"],
  }[state];
  $("link-title").textContent = title;
  $("link-text").textContent = text;
  $("link-action").textContent = action;
}

$("link-action").addEventListener("click", async () => {
  showError("connect-error");
  $("connect-unsigned").checked = (await attempt("unsigned_allowed")) ?? false;
  $("connect").showModal();
  await loadMicrophones();
});

async function changeConnection(command, args, done) {
  const buttons = $("connect").querySelectorAll("button");
  buttons.forEach((b) => (b.disabled = true));
  showError("connect-error");
  try {
    await invoke(command, args);
    $("connect").close();
    toast(done);
  } catch (error) {
    showError("connect-error", String(error));
  }
  buttons.forEach((b) => (b.disabled = false));
  await loadMicrophones();
}

$("connect-go").addEventListener("click", () => {
  const args = { id: $("connect-mic").value, allowUnsigned: $("connect-unsigned").checked };
  changeConnection("connect_microphone", args, "Mikrofon bağlandı. Discord açıksa sesli kanala yeniden katıl.");
});
$("connect-remove").addEventListener("click", () => {
  changeConnection("disconnect_microphones", {}, "Bağlantı kaldırıldı, mikrofon ayarları eski haline döndü.");
});

/* ---- live status ---- */

function meter(id, peak) {
  const element = $(id).firstElementChild;
  const level = peak > 0 ? Math.min(1, Math.max(0, 1 + Math.log10(peak) / 2.4)) : 0;
  const shown = Math.max(level, (element.level ?? 0) - 0.06);
  if (shown === element.level) return;
  element.level = shown;
  element.style.transform = `scaleX(${shown.toFixed(3)})`;
}

async function poll() {
  try {
    const status = await invoke("status");
    meter("send-meter", status.sendPeak);
    meter("mic-meter", status.micPeak);
    renderLink(status.live);
    if ($("monitor-error").textContent !== (status.monitorError ?? "")) showError("monitor-error", status.monitorError);
    const now = new Map(status.playing.map((p) => [p.sound, p.progress]));
    for (const [id, pad] of pads) {
      if (!now.has(id) && !playing.has(id)) continue;
      pad.root.classList.toggle("playing", now.has(id));
      pad.play.setAttribute("aria-pressed", String(now.has(id)));
      drawWave(pad, now.get(id));
    }
    playing = now;
  } finally {
    setTimeout(poll, document.hidden ? 500 : 50);
  }
}

new ResizeObserver(() => pads.forEach((pad, id) => drawWave(pad, playing.get(id)))).observe($("pads"));

(async () => {
  await refresh();
  renderSettings();
  renderLink(false);
  poll();
  await Promise.all([loadOutputs(), loadMicrophones()]);
})();
