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
  try {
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
  } catch (e) {
    log("Fehler: " + (e && e.message ? e.message : e));
    setStatus(result, "Installation fehlgeschlagen: " + (e && e.message ? e.message : e) +
      ". Kabel prüfen, neu verbinden und nochmal.", "bad");
  } finally {
    $("connect").disabled = false;
    $("flash").disabled = !transport || !flashArgs;
  }
}

if (checkBrowser()) {
  $("connect").disabled = false;
}
$("connect").addEventListener("click", connect);
$("flash").addEventListener("click", flash);
loadFirmwareInfo();
