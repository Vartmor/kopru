const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);

let status = null;
let primaryAction = null;
let pending = null;
let refreshing = false;
let lastLogKey = "";

function write(id, text) {
  const element = $(id);
  if (element.textContent !== text) element.textContent = text;
}

function message(id, text) {
  write(id, text || "");
  $(id).hidden = !text;
}

function connectionRow(id, result, checking) {
  const state = checking || !result ? "idle" : result.ok ? "ok" : "bad";
  $(id).dataset.state = state;
  const text = checking ? "Kontrol ediliyor…"
    : !result ? "Bekliyor"
    : result.ok ? `Başarılı · ${result.ms} ms`
    : "Başarısız";
  write(id, text);
}

function render(s) {
  const { discord, install, report } = s;
  const installing = ["downloading", "installing"].includes(install.phase);
  const checking = s.checking || pending === "run_test";
  const locked = s.working || Boolean(pending);
  let state = "idle";
  let title = "Discord kapalı";
  let detail = "Açmadan önce bağlantı kontrol edilir.";
  let label = "Discord’u aç";
  primaryAction = "open_discord";

  if (installing || (locked && pending !== "run_test")) {
    state = "busy";
    if (installing) title = install.phase === "downloading" ? "Discord indiriliyor" : "Discord kuruluyor";
    else if (pending === "close_discord") title = "Discord kapatılıyor";
    else title = checking ? "Bağlantı kontrol ediliyor" : "Discord hazırlanıyor";
    detail = "";
    primaryAction = null;
  } else if (!discord.installed) {
    title = "Discord kurulu değil";
    detail = "Resmî kurulum dosyası Köprü üzerinden indirilir.";
    label = "Discord’u kur";
    primaryAction = "install_discord";
  } else if (discord.running && discord.proxied) {
    title = "Discord süreci açık";
    detail = "Açılış ve güncelleme durumu Discord penceresinde görünür.";
    primaryAction = "restart_discord";
    label = "Yeniden başlat";
  } else if (discord.running) {
    state = "warn";
    title = "Discord köprüsüz açık";
    detail = "Köprü üzerinden yeniden başlatabilirsin.";
    label = "Yeniden başlat";
    primaryAction = "restart_discord";
  } else if (report?.error) {
    state = "bad";
    detail = "Açılış için bağlantı testinin geçmesi gerekiyor.";
  }

  $("status").dataset.state = state;
  write("status-title", title);
  write("status-detail", detail);
  $("status-detail").hidden = !detail;
  $("primary").hidden = !primaryAction;
  $("primary").disabled = locked || checking;
  $("primary").classList.toggle("primary", !discord.running);
  if (primaryAction) write("primary", label);
  $("close").hidden = !discord.running || locked;
  $("test").disabled = checking || locked;
  write("test", checking ? "Test ediliyor…" : "Test et");

  $("install").hidden = !installing;
  if (installing) {
    const bar = $("install-bar");
    if (install.phase === "downloading" && install.total > 0) {
      bar.value = Math.min(100, Math.floor(install.downloaded * 100 / install.total));
      write("install-text", `${Math.floor(install.downloaded / 1048576)} / ${Math.ceil(install.total / 1048576)} MB`);
    } else {
      bar.removeAttribute("value");
      write("install-text", install.phase === "downloading" ? "İndiriliyor…" : "Kuruluyor…");
    }
  }

  connectionRow("dns-result", report && { ok: report.dns_ok, ms: report.dns_ms }, checking);
  connectionRow("gateway-result", report?.gateway, checking);
  $("updates-row").hidden = !s.windows;
  if (s.windows) connectionRow("updates-result", report?.updates, checking);
  message("test-error", checking ? "" : report?.error);

  for (const box of document.querySelectorAll("input[data-key]")) {
    if (box.dataset.pending) continue;
    const key = box.dataset.key;
    box.checked = key === "start_with_system" ? s.start_with_system : Boolean(s.settings[key]);
  }

  write("version", `v${s.version}`);
  write("stats", `${s.total} bağlantı · ${s.failed} hata`);
  $("copy-log").disabled = s.log.length === 0;
  write("footer-info", `127.0.0.1:${s.port} · ${s.doh}`);
  const key = s.log.length ? `${s.log.length}:${s.log.at(-1).ts}:${s.log.at(-1).msg}` : "0";
  if (key !== lastLogKey) {
    lastLogKey = key;
    const pre = $("log");
    const atBottom = pre.scrollTop + pre.clientHeight >= pre.scrollHeight - 4;
    pre.replaceChildren(...s.log.map(({ level, ts, msg }) => {
      const line = document.createElement("div");
      line.className = level;
      line.textContent = `${new Date(ts).toLocaleTimeString("tr-TR", { hour12: false })}  ${msg}`;
      return line;
    }));
    if (atBottom) pre.scrollTop = pre.scrollHeight;
  }
}

async function refresh() {
  if (refreshing) return;
  refreshing = true;
  try {
    status = await invoke("get_status");
    render(status);
  } catch (error) {
    message("message", String(error));
  } finally {
    refreshing = false;
  }
}

async function run(command) {
  if (!command || pending) return;
  pending = command;
  message("message", "");
  if (status) render(status);
  let failure;
  try {
    await invoke(command);
  } catch (error) {
    failure = String(error);
  } finally {
    pending = null;
    await refresh();
  }
  if (failure && failure !== status?.report?.error) message("message", failure);
}

$("primary").addEventListener("click", () => run(primaryAction));
$("close").addEventListener("click", () => run("close_discord"));
$("test").addEventListener("click", () => run("run_test"));
$("copy-log").addEventListener("click", async () => {
  const log = $("log");
  const text = Array.from(log.children, (line) => line.textContent).join("\n");
  if (!text) return;
  try {
    await navigator.clipboard.writeText(text);
    write("copy-result", "Kopyalandı");
  } catch {
    const selection = window.getSelection();
    const range = document.createRange();
    range.selectNodeContents(log);
    selection.removeAllRanges();
    selection.addRange(range);
    if (document.execCommand("copy")) {
      selection.removeAllRanges();
      write("copy-result", "Kopyalandı");
    } else {
      write("copy-result", "Kayıtlar seçildi. Ctrl+C ile kopyala.");
    }
  }
});
$("quit").addEventListener("click", () => invoke("quit_app"));

for (const box of document.querySelectorAll("input[data-key]")) {
  box.addEventListener("change", async () => {
    box.dataset.pending = "1";
    box.disabled = true;
    try {
      await invoke("set_setting", { key: box.dataset.key, value: box.checked });
      message("message", "");
    } catch (error) {
      box.checked = !box.checked;
      message("message", `Ayar kaydedilemedi: ${error}`);
    } finally {
      box.disabled = false;
      delete box.dataset.pending;
    }
  });
}
refresh();
setInterval(refresh, 650);
