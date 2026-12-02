const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);

let busy = false;
let primaryAction = null;
let lastLogKey = "";

function ago(ms) {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 5) return "az önce";
  if (s < 60) return `${s} sn önce`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m} dk önce`;
  return `${Math.round(m / 60)} sa önce`;
}

function clock(ts) {
  return new Date(ts).toLocaleTimeString("tr-TR", { hour12: false });
}

function showMessage(text) {
  const m = $("message");
  m.textContent = text || "";
  m.hidden = !text;
}

function render(s) {
  const d = s.discord;
  let state, title, detail, label;
  if (!d.installed) {
    state = "missing";
    title = "Discord bulunamadı";
    detail = "Önce Discord'u kur, sonra “Yeniden dene”ye bas.";
    label = "Yeniden dene";
    primaryAction = null;
  } else if (d.running && d.proxied) {
    state = "ok";
    title = "Discord köprüyle çalışıyor";
    detail = s.last_ok
      ? `Son bağlantı ${ago(Date.now() - s.last_ok)} · ${s.active} etkin bağlantı`
      : "Bağlanıyor…";
    label = "Discord'u öne getir";
    primaryAction = "open_discord";
  } else if (d.running) {
    state = "warn";
    title = "Discord köprüsüz açık";
    detail = "Bu şekilde bağlanamaz, köprüyle yeniden başlatılmalı."
      + (s.settings.auto_fix ? " Birkaç saniye içinde otomatik düzeltilecek." : "");
    label = "Köprüyle yeniden başlat";
    primaryAction = "restart_discord";
  } else {
    state = "idle";
    title = "Köprü hazır";
    detail = `${d.installed} kapalı.`;
    label = "Discord'u aç";
    primaryAction = "open_discord";
  }

  $("status").dataset.state = state;
  $("status-title").textContent = title;
  $("status-detail").textContent = detail;
  if (!busy) {
    $("primary").textContent = label;
    $("primary").disabled = false;
  }
  $("close").disabled = busy || !d.running;
  $("test").disabled = busy;

  for (const box of document.querySelectorAll("input[data-key]")) {
    if (box.dataset.pending) continue;
    const key = box.dataset.key;
    box.checked = key === "start_with_system" ? s.start_with_system : !!s.settings[key];
  }

  $("stats").textContent = `${s.total} bağlantı · ${s.failed} hata`;
  $("footer-info").textContent = `v${s.version} · 127.0.0.1:${s.port} · DNS: ${s.doh}`;

  const key = s.log.length ? `${s.log.length}:${s.log[s.log.length - 1].ts}` : "0";
  if (key !== lastLogKey) {
    lastLogKey = key;
    const pre = $("log");
    const atBottom = pre.scrollTop + pre.clientHeight >= pre.scrollHeight - 4;
    pre.replaceChildren(...s.log.map((l) => {
      const line = document.createElement("div");
      line.className = l.level;
      line.textContent = `${clock(l.ts)}  ${l.msg}`;
      return line;
    }));
    if (atBottom) pre.scrollTop = pre.scrollHeight;
  }
}

async function refresh() {
  try {
    render(await invoke("get_status"));
  } catch (e) {
    showMessage(`Durum alınamadı: ${e}`);
  }
}

async function run(cmd, workingLabel) {
  if (busy) return;
  busy = true;
  showMessage("");
  const btn = $("primary");
  if (workingLabel) {
    btn.textContent = workingLabel;
    btn.disabled = true;
  }
  try {
    await invoke(cmd);
  } catch (e) {
    showMessage(String(e));
  } finally {
    busy = false;
    refresh();
  }
}

$("primary").addEventListener("click", () => {
  if (!primaryAction) return refresh();
  run(primaryAction, primaryAction === "restart_discord" ? "Yeniden başlatılıyor…" : "Açılıyor…");
});

$("close").addEventListener("click", () => run("close_discord", "Kapatılıyor…"));

$("test").addEventListener("click", async () => {
  const out = $("test-result");
  out.hidden = false;
  out.className = "test";
  out.textContent = "Test ediliyor…";
  $("test").disabled = true;
  try {
    const r = await invoke("run_test");
    const mark = (ok) => (ok ? "✓" : "✗");
    out.textContent = `DNS ${mark(r.dns_ok)} ${r.dns_ms} ms (${r.dns_provider}) · Discord ${mark(r.https_ok)} ${r.https_ms} ms`
      + (r.error ? `\n${r.error}` : "");
    out.className = `test ${r.https_ok ? "ok" : "bad"}`;
  } catch (e) {
    out.textContent = String(e);
    out.className = "test bad";
  } finally {
    $("test").disabled = false;
  }
});

for (const box of document.querySelectorAll("input[data-key]")) {
  box.addEventListener("change", async () => {
    box.dataset.pending = "1";
    try {
      await invoke("set_setting", { key: box.dataset.key, value: box.checked });
      showMessage("");
    } catch (e) {
      box.checked = !box.checked;
      showMessage(`Ayar kaydedilemedi: ${e}`);
    } finally {
      delete box.dataset.pending;
    }
  });
}

$("quit").addEventListener("click", () => invoke("quit_app"));

refresh();
setInterval(refresh, 1500);
