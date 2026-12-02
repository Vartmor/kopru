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

function mb(bytes) {
  return (bytes / 1048576).toFixed(bytes < 10485760 ? 1 : 0);
}

function render(s) {
  const d = s.discord;
  const ins = s.install;
  const installing = ins.phase === "downloading" || ins.phase === "installing";
  let state, title, detail, label;
  if (installing) {
    state = "busy";
    title = ins.phase === "downloading" ? "Discord indiriliyor" : "Discord kuruluyor";
    detail = ins.phase === "downloading"
      ? "Resmi kurulum dosyası köprü üzerinden indiriliyor."
      : "Birazdan Discord köprüyle açılacak.";
    label = "Lütfen bekle…";
    primaryAction = null;
  } else if (!d.installed) {
    state = "missing";
    title = "Discord kurulu değil";
    detail = "Köprü, Discord'u engele takılmadan resmi sitesinden indirip kurabilir.";
    label = "Discord'u indir ve kur";
    primaryAction = "install_discord";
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

  const box = $("install");
  box.hidden = !installing;
  if (installing) {
    const bar = $("install-bar");
    if (ins.phase === "downloading" && ins.total > 0) {
      bar.value = Math.floor((ins.downloaded / ins.total) * 100);
      $("install-text").textContent = `${mb(ins.downloaded)} / ${mb(ins.total)} MB`;
    } else {
      bar.removeAttribute("value"); // belirsiz ilerleme
      $("install-text").textContent = ins.phase === "downloading" ? `${mb(ins.downloaded)} MB` : "Kuruluyor…";
    }
  }

  $("status").dataset.state = state;
  $("status-title").textContent = title;
  $("status-detail").textContent = detail;
  if (!busy) {
    $("primary").textContent = label;
    $("primary").disabled = installing;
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

const WORKING = {
  restart_discord: "Yeniden başlatılıyor…",
  install_discord: "İndirme başlıyor…",
  open_discord: "Açılıyor…",
};

$("primary").addEventListener("click", () => {
  if (!primaryAction) return refresh();
  if (primaryAction === "install_discord") {
    // Uzun sürer: düğmeyi kilitleme, durum ekranı ilerlemeyi gösterir.
    showMessage("");
    invoke("install_discord").catch((e) => showMessage(String(e))).finally(refresh);
    setTimeout(refresh, 300);
    return;
  }
  run(primaryAction, WORKING[primaryAction]);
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
    const provider = r.dns_ok ? ` (${r.dns_provider})` : "";
    const lines = [
      `DNS ${mark(r.dns_ok)} ${r.dns_ms} ms${provider} · Discord ${mark(r.https_ok)} ${r.https_ms} ms`,
    ];
    if (r.error) lines.push(r.error);
    for (const { name, ok, ms, detail } of r.providers) {
      lines.push(`${mark(ok)} ${name} · ${ms} ms · ${detail}`);
    }
    out.textContent = lines.join("\n");
    out.className = `test ${r.dns_ok && r.https_ok ? "ok" : "bad"}`;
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
