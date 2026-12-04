// Flash-Seite für das IDA Board. Nutzt esptool-js (Espressif) im Browser.
// Am PC über Web Serial, auf Android über WebUSB mit dem web-serial-polyfill (USB direkt am ESP32-S3, CDC-ACM).
import { ESPLoader, Transport } from "./vendor/esptool-0.7.1.js";
import { serial as usbSerial } from "./vendor/web-serial-polyfill-1.0.15.js";

const ESPRESSIF_VID = 0x303a;
const $ = (id) => document.getElementById(id);
const logEl = $("log");

let serialApi = null; // navigator.serial oder Polyfill
let transport = null;
let loader = null;
let flashArgs = null;
let flashing = false;

function log(text) {
  logEl.textContent += text + "\n";
  logEl.scrollTop = logEl.scrollHeight;
}

function setStatus(el, text, cls) {
  el.textContent = text;
  el.className = "status " + (cls || "");
}

const terminal = {
  clean() {},
  writeLine(d) { log(d); },
  write(d) { logEl.textContent += d; },
};

function checkBrowser() {
  const check = $("check");
  const hint = $("checkHint").firstElementChild;
  if (!window.isSecureContext) {
    setStatus(check, "Diese Seite muss über https laufen", "bad");
    hint.textContent = "Der Browser gibt USB nur auf sicheren Seiten frei. Öffne die https-Adresse " +
      "oder trage diese Adresse in Chrome unter chrome://flags → „Insecure origins treated as secure“ ein.";
    return false;
  }
  if ("serial" in navigator) {
    serialApi = navigator.serial;
    setStatus(check, "USB bereit", "ok");
    hint.textContent = "Web Serial";
    return true;
  }
  if ("usb" in navigator) {
    serialApi = usbSerial;
    setStatus(check, "USB bereit", "ok");
    hint.textContent = "WebUSB (Android)";
    return true;
  }
  setStatus(check, "Dieser Browser kann kein USB", "bad");
  hint.textContent = "Nimm Chrome auf Android oder Chrome/Edge am PC. iPhone/Safari geht nicht.";
  return false;
}

async function loadFirmwareInfo() {
  try {
    const v = await fetch("fw/version.txt", { cache: "no-store" });
    $("version").textContent = v.ok ? (await v.text()).trim() : "?";
    const a = await fetch("fw/flasher_args.json", { cache: "no-store" });
    if (!a.ok) throw new Error("HTTP " + a.status);
    flashArgs = await a.json();
  } catch (e) {
    $("version").textContent = "fehlt";
    setStatus($("result"), "Firmware-Dateien fehlen auf dem Server (" + e.message + ")", "bad");
  }
}

async function connect() {
  const chipEl = $("chip").firstElementChild;
  $("connect").disabled = true;
  flashing = true; // kein Auto-Verbinden für Einstellungen, solange installiert wird
  try {
    await closeCfg();
    if (transport) {
      await transport.disconnect().catch(() => {});
    }
    const port = await serialApi.requestPort({ filters: [{ usbVendorId: ESPRESSIF_VID }] });
    transport = new Transport(port, false);
    loader = new ESPLoader({ transport, baudrate: 921600, terminal, debugLogging: false });
    chipEl.textContent = "Verbinde …";
    const chip = await loader.main();
    if (!/ESP32-S3/i.test(chip)) {
      chipEl.textContent = "Falscher Chip: " + chip + ". Diese Firmware ist nur für ESP32-S3.";
      chipEl.className = "bad";
      await transport.disconnect().catch(() => {});
      transport = null;
      return;
    }
    chipEl.textContent = "Verbunden: " + chip;
    chipEl.className = "ok";
    $("flash").disabled = !flashArgs;
  } catch (e) {
    log("Fehler: " + (e && e.message ? e.message : e));
    chipEl.className = "bad";
    chipEl.textContent = e && e.name === "NotFoundError"
      ? "Kein Board gewählt."
      : "Verbindung klappt nicht. BOOT halten, RESET drücken, BOOT loslassen, dann nochmal.";
    if (transport) {
      await transport.disconnect().catch(() => {});
      transport = null;
    }
  } finally {
    $("connect").disabled = false;
    if (!transport) flashing = false;
  }
}

async function fetchBin(path) {
  const r = await fetch("fw/" + path, { cache: "no-store" });
  if (!r.ok) throw new Error(path + ": HTTP " + r.status);
  return new Uint8Array(await r.arrayBuffer());
}

async function flash() {
  const result = $("result");
  const progress = $("progress");
  $("flash").disabled = true;
  $("connect").disabled = true;
  try {
    setStatus(result, "Lade Firmware …");
    const entries = Object.entries(flashArgs.flash_files)
      .map(([addr, path]) => ({ addr: parseInt(addr, 16), path }))
      .sort((a, b) => a.addr - b.addr);
    const fileArray = [];
    let total = 0;
    for (const e of entries) {
      const data = await fetchBin(e.path);
      fileArray.push({ data, address: e.addr });
      total += data.length;
      log(`${e.path} → 0x${e.addr.toString(16)} (${data.length} Bytes)`);
    }
    const eraseAll = $("eraseAll").checked;
    setStatus(result, eraseAll ? "Lösche alles und installiere … (dauert etwas)" : "Installiere …");
    progress.hidden = false;
    progress.value = 0;
    const sizes = fileArray.map((f) => f.data.length);
    await loader.writeFlash({
      fileArray,
      flashMode: "keep",
      flashFreq: "keep",
      flashSize: "keep",
      eraseAll,
      compress: true,
      reportProgress: (i, written, size) => {
        const before = sizes.slice(0, i).reduce((s, n) => s + n, 0);
        const done = before + (written / size) * sizes[i];
        progress.value = Math.min(100, Math.round((done / total) * 100));
      },
    });
    progress.value = 100;
    try {
      await loader.after("hard_reset");
    } catch (e) {
      // Beim Neustart trennt sich die USB-Verbindung des ESP32-S3: das ist normal
    }
    await transport.disconnect().catch(() => {});
    transport = null;
    setStatus(result, "Fertig! Falls das Board nicht von selbst neu startet: RESET drücken." +
      (eraseAll ? " Danach leuchtet es lila – jetzt einrichten." : ""), "ok");
    $("chip").firstElementChild.textContent = "";
    // nach dem Neustart direkt die Einstellungen öffnen (falls das Anstecken-Ereignis nicht kommt)
    setTimeout(autoConnect, 4000);
  } catch (e) {
    log("Fehler: " + (e && e.message ? e.message : e));
    setStatus(result, "Installation fehlgeschlagen: " + (e && e.message ? e.message : e) +
      ". Kabel prüfen, neu verbinden und nochmal.", "bad");
  } finally {
    $("connect").disabled = false;
    $("flash").disabled = !transport || !flashArgs;
    flashing = false; // Board startet neu: das Wieder-Anstecken öffnet die Einstellungen von selbst
  }
}

// ---------- Einstellungen per USB ----------
// Die Firmware hört auf dem USB-Kabel auf JSON-Zeilen ({"cmd":"get"|"scan"|"set"}) und antwortet mit
// "IDA:{json}" (firmware/main/usbcfg.c). Alles andere auf der Leitung sind Logs.

const STORE = "ida-board-cfg"; // merkt sich WLAN-Name, Server, Raum fürs nächste Board (nie Passwort/Schlüssel)
let defaults = { server: "", token: "" }; // Vorgaben vom Server (board-config.json)
let cfgPort = null;
let cfgReader = null;
let cfgWaiters = [];
let cfgBoard = null;
let cfgBusy = false;

async function loadDefaults() {
  try {
    const r = await fetch("board-config.json", { cache: "no-store" });
    if (r.ok) defaults = Object.assign(defaults, await r.json());
  } catch (e) {
    // keine Vorgaben: Felder bleiben leer
  }
}

function remembered() {
  try { return JSON.parse(localStorage.getItem(STORE)) || {}; } catch (e) { return {}; }
}

function onBoardMessage(msg) {
  const waiting = cfgWaiters;
  cfgWaiters = [];
  for (const w of waiting) {
    if (w.types.includes(msg.type)) w.resolve(msg);
    else cfgWaiters.push(w);
  }
}

function waitFor(types, ms) {
  return new Promise((resolve, reject) => {
    const w = { types, resolve };
    cfgWaiters.push(w);
    setTimeout(() => {
      cfgWaiters = cfgWaiters.filter((x) => x !== w);
      reject(new Error("Board antwortet nicht"));
    }, ms);
  });
}

async function readLoop(port) {
  const decoder = new TextDecoder();
  let buf = "";
  try {
    cfgReader = port.readable.getReader();
    for (;;) {
      const { value, done } = await cfgReader.read();
      if (done) break;
      buf += decoder.decode(value, { stream: true });
      let nl;
      while ((nl = buf.search(/[\r\n]/)) >= 0) {
        const line = buf.slice(0, nl);
        buf = buf.slice(nl + 1);
        const at = line.indexOf("IDA:{");
        if (at >= 0) {
          try { onBoardMessage(JSON.parse(line.slice(at + 4))); } catch (e) { log("? " + line); }
        } else if (line.trim()) {
          log(line.replace(/\x1b\[[0-9;]*m/g, ""));
        }
      }
      if (buf.length > 4096) buf = "";
    }
  } catch (e) {
    // Board neu gestartet oder abgesteckt
  } finally {
    try { cfgReader.releaseLock(); } catch (e) {}
    cfgReader = null;
  }
}

async function send(obj) {
  const writer = cfgPort.writable.getWriter();
  try {
    await writer.write(new TextEncoder().encode("\n" + JSON.stringify(obj) + "\n"));
  } finally {
    writer.releaseLock();
  }
}

async function closeCfg() {
  if (!cfgPort) return;
  const port = cfgPort;
  cfgPort = null;
  if (cfgReader) await cfgReader.cancel().catch(() => {});
  await port.close().catch(() => {});
}

async function askInfo() {
  // Beim Öffnen startet das Board evtl. neu: bis zu dreimal fragen
  for (let i = 0; i < 3; i++) {
    const p = waitFor(["info"], 2500);
    await send({ cmd: "get" });
    try { return await p; } catch (e) { /* nochmal */ }
  }
  throw new Error("Board antwortet nicht");
}

function showStatus(info) {
  const parts = [
    `Board <b>${info.id}</b>, Firmware ${info.fw}`,
    info.wifi ? `<span class="ok">WLAN verbunden</span>${info.ip ? " (" + info.ip + ")" : ""}`
      : `<span class="${info.complete ? "warn" : "bad"}">WLAN nicht verbunden</span>`,
    info.server_ok ? `<span class="ok">Server verbunden</span>`
      : `<span class="${info.complete ? "warn" : "bad"}">Server nicht verbunden</span>`,
  ];
  // Technische Angaben zur Fehlersuche (Firmware ab 0.3.7)
  if (info.wifi && !info.server_ok && info.ram) {
    const d = document.createElement("small");
    d.textContent = `${info.server}: ${info.server_error || "verbindet noch …"} · RAM ${info.ram}/${info.ram_block}`;
    parts.push(d.outerHTML);
  }
  if (!info.complete) parts.push("Noch nicht eingerichtet.");
  $("cfgStatus").innerHTML = parts.join("<br>");
}

function fillForm(info) {
  const mem = remembered();
  const set = (id, v) => { $(id).value = v || ""; };
  set("ssid", info.ssid || mem.ssid);
  set("pass", "");
  $("pass").placeholder = info.has_pass ? "gespeichert – leer lassen = unverändert" : "";
  set("server", info.server || defaults.server || mem.server);
  // Schlüssel aus der Server-Vorgabe immer mitschicken: so passt er auch, wenn er sich geändert hat
  set("token", defaults.token);
  $("token").placeholder = info.has_token ? "gespeichert – leer lassen = unverändert"
    : "nur nötig übers Internet";
  set("room", info.room || mem.room);
  $("cfgForm").hidden = false;
}

async function openCfgPort() {
  const filters = [{ usbVendorId: ESPRESSIF_VID }];
  const known = (await serialApi.getPorts().catch(() => [])) || [];
  const port = known.find((p) => (p.getInfo ? p.getInfo().usbVendorId : ESPRESSIF_VID) === ESPRESSIF_VID)
    || await serialApi.requestPort({ filters });
  await port.open({ baudRate: 115200 });
  return port;
}

// Einstellungen öffnen. auto: ohne Klick (Board angesteckt oder schon freigegeben), nur mit erlaubtem Port.
async function cfgConnect(opts = {}) {
  const st = $("cfgStatus");
  const res = $("cfgResult");
  if (cfgBusy) return;
  cfgBusy = true;
  setStatus(res, "");
  $("cfgConnect").disabled = true;
  try {
    // Läuft noch die Installations-Verbindung, hängt das Board im Flash-Modus: freigeben und neu starten
    if (transport && !opts.auto) {
      try { await loader.after("hard_reset"); } catch (e) {}
      await transport.disconnect().catch(() => {});
      transport = null;
      flashing = false;
      $("flash").disabled = true;
      $("chip").firstElementChild.textContent = "";
      await new Promise((r) => setTimeout(r, 1500));
    }
    await closeCfg();
    st.textContent = "Verbinde …";
    if (opts.port) {
      await opts.port.open({ baudRate: 115200 });
      cfgPort = opts.port;
    } else {
      try {
        cfgPort = await openCfgPort();
      } catch (e) {
        if (e && e.name === "NotFoundError") throw new Error("Kein Board gewählt");
        // alter Port nach Neustart ungültig: neu auswählen lassen
        cfgPort = await serialApi.requestPort({ filters: [{ usbVendorId: ESPRESSIF_VID }] });
        await cfgPort.open({ baudRate: 115200 });
      }
    }
    readLoop(cfgPort);
    st.textContent = "Frage das Board …";
    cfgBoard = await askInfo();
    showStatus(cfgBoard);
    fillForm(cfgBoard);
    $("cfgAuto").firstElementChild.textContent = "";
    showCfgFirst();
    if (!cfgBoard.wifi) scanNets();
    watchStatus();
  } catch (e) {
    log("Einstellungen: " + (e && e.message ? e.message : e));
    st.textContent = "";
    if (opts.auto) {
      // Ohne Klick gestartet: leise bleiben, nur Hinweis
      $("cfgAuto").firstElementChild.textContent = "Board gefunden, antwortet aber nicht. Neue Firmware oben " +
        "installieren oder kurz RESET drücken.";
    } else {
      setStatus(res, (e && e.message === "Kein Board gewählt") ? "Kein Board gewählt."
        : "Keine Antwort vom Board. Kurz RESET drücken (oder neu anstecken) und nochmal. " +
          "Hat das Board noch eine alte Firmware, erst oben installieren.", "bad");
    }
    await closeCfg();
  } finally {
    $("cfgConnect").disabled = false;
    cfgBusy = false;
  }
}

// Einstellungen nach oben holen, sobald ein Board antwortet
function showCfgFirst() {
  const card = $("cfgCard");
  const first = document.querySelector("main .card");
  if (first !== card) first.parentNode.insertBefore(card, first);
  card.scrollIntoView({ behavior: "smooth", block: "start" });
}

// Nach dem Neustart verbindet sich das Board erst: Status noch eine Weile nachfragen (nur Anzeige, Formular bleibt)
let watchTimer = null;
function watchStatus() {
  clearTimeout(watchTimer);
  let rounds = 0;
  const tick = async () => {
    if (!cfgPort || !cfgBoard || !cfgBoard.complete || (cfgBoard.wifi && cfgBoard.server_ok) || ++rounds > 15) return;
    try {
      const p = waitFor(["info"], 2500);
      await send({ cmd: "get" });
      cfgBoard = await p;
      showStatus(cfgBoard);
    } catch (e) {}
    watchTimer = setTimeout(tick, 3000);
  };
  watchTimer = setTimeout(tick, 3000);
}

// Ohne Klick verbinden, wenn das Board schon einmal freigegeben wurde (der Browser verlangt das erste Mal einen Klick)
async function autoConnect() {
  if (!serialApi || flashing || transport || cfgPort || cfgBusy) return;
  let ports = [];
  try { ports = (await serialApi.getPorts()) || []; } catch (e) {}
  const port = ports.find((p) => !p.getInfo || p.getInfo().usbVendorId === ESPRESSIF_VID);
  if (!port) {
    $("cfgAuto").firstElementChild.textContent = "Board anstecken. Beim ersten Mal einmal „Einstellungen vom Board lesen“ " +
      "antippen und das Board freigeben – danach öffnen sich die Einstellungen beim Anstecken von selbst.";
    return;
  }
  await cfgConnect({ auto: true, port });
}

function watchUsb() {
  const target = "serial" in navigator ? navigator.serial : navigator.usb;
  if (!target || !target.addEventListener) return;
  target.addEventListener("connect", () => {
    // kurz warten, bis die Firmware hochgefahren ist
    setTimeout(autoConnect, 1500);
  });
  target.addEventListener("disconnect", async () => {
    if (!cfgPort) return;
    await closeCfg();
    clearTimeout(watchTimer);
    $("cfgStatus").textContent = "Board abgesteckt oder startet neu …";
  });
}

async function scanNets() {
  if (!cfgPort) return;
  const btn = $("scan");
  btn.disabled = true;
  btn.textContent = "Suche …";
  try {
    const p = waitFor(["scan"], 15000);
    await send({ cmd: "scan" });
    const r = await p;
    if (!r.ok) throw new Error(r.error || "Suche fehlgeschlagen");
    const seen = new Set();
    const list = $("nets");
    const box = $("netList");
    list.innerHTML = "";
    box.innerHTML = "";
    for (const n of r.nets.sort((a, b) => b.rssi - a.rssi)) {
      if (seen.has(n.ssid)) continue;
      seen.add(n.ssid);
      const strength = n.rssi > -60 ? "stark" : n.rssi > -75 ? "mittel" : "schwach";
      const o = document.createElement("option");
      o.value = n.ssid;
      o.label = strength;
      list.appendChild(o);
      // Sichtbare Liste: die Vorschläge im Feld zeigt Chrome nur beim Tippen und gefiltert nach dem Inhalt
      const b = document.createElement("button");
      b.type = "button";
      b.className = "alt" + (n.ssid === $("ssid").value ? " on" : "");
      b.textContent = n.ssid + " · " + strength;
      b.addEventListener("click", () => {
        $("ssid").value = n.ssid;
        for (const x of box.querySelectorAll("button")) x.classList.toggle("on", x === b);
        $("pass").focus();
      });
      box.appendChild(b);
    }
    btn.textContent = seen.size + " gefunden";
    if (!seen.size) box.innerHTML = "<small>Keine WLANs gefunden. Board näher an den Router und nochmal suchen.</small>";
  } catch (e) {
    log("WLAN-Suche: " + e.message);
    btn.textContent = "Suchen";
    const box = $("netList");
    box.innerHTML = "";
    const m = document.createElement("small");
    m.textContent = "Suche ging nicht: " + e.message + ". Nochmal auf „Suchen“ tippen.";
    box.appendChild(m);
  } finally {
    btn.disabled = false;
  }
}

async function cfgSave(ev) {
  ev.preventDefault();
  const res = $("cfgResult");
  if (!cfgPort) {
    setStatus(res, "Erst „Einstellungen vom Board lesen“.", "bad");
    return;
  }
  const v = (id) => $(id).value.trim();
  const msg = { cmd: "set", ssid: v("ssid"), pass: $("pass").value, server: v("server"),
    token: v("token"), room: v("room") };
  if (!msg.ssid || !msg.server) {
    setStatus(res, "WLAN-Name und Server ausfüllen.", "bad");
    return;
  }
  if (!cfgBoard.has_pass && !msg.pass && !confirm("Kein WLAN-Passwort eingetragen. Ist das WLAN offen?")) return;
  if (!cfgBoard.has_pass && !msg.pass) msg.open = true;
  $("cfgSave").disabled = true;
  try {
    setStatus(res, "Speichere …");
    const p = waitFor(["set"], 5000);
    await send(msg);
    const r = await p;
    if (!r.ok) throw new Error(r.error || "Speichern fehlgeschlagen");
    localStorage.setItem(STORE, JSON.stringify({ ssid: msg.ssid, server: msg.server, room: msg.room }));
    setStatus(res, "Gespeichert. Das Board startet neu und verbindet sich – der Status erscheint gleich " +
      "hier von selbst.", "ok");
    $("cfgForm").hidden = true;
    $("cfgStatus").textContent = "";
    await closeCfg();
  } catch (e) {
    setStatus(res, "Nicht gespeichert: " + e.message, "bad");
  } finally {
    $("cfgSave").disabled = false;
  }
}

if (checkBrowser()) {
  $("connect").disabled = false;
  $("cfgConnect").disabled = false;
}
$("cfgConnect").addEventListener("click", () => cfgConnect());
$("scan").addEventListener("click", scanNets);
$("cfgForm").addEventListener("submit", cfgSave);
// Vorgaben laden, dann ein schon freigegebenes, angestecktes Board direkt öffnen
loadDefaults().then(() => { if (serialApi) { watchUsb(); autoConnect(); } });
$("connect").addEventListener("click", connect);
$("flash").addEventListener("click", flash);
loadFirmwareInfo();
