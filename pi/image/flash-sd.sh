#!/usr/bin/env bash
# IDA Station: SD-Karte direkt vom PC beschreiben (Linux und macOS).
# Aufruf (den Befehl zeigt IDA unter Einstellungen -> Lautsprecher -> SD-Karte):
#   curl -fsSL https://github.com/L8teNever/ida-speaker/releases/download/pi-latest/flash-sd.sh | sudo bash -s -- --ssid "MeinWLAN" --host ida-station --room Wohnzimmer
set -euo pipefail

URL="https://github.com/L8teNever/ida-speaker/releases/download/pi-latest/ida-station.img.gz"
SSID=""; HOST="ida-station"; ROOM=""; COUNTRY="DE"
while [ $# -gt 0 ]; do
  case "$1" in
    --ssid) SSID="$2"; shift 2;; --host) HOST="$2"; shift 2;; --room) ROOM="$2"; shift 2;; --server) BSERVER="$2"; shift 2;; --token) BTOKEN="$2"; shift 2;;
    --country) COUNTRY="$2"; shift 2;; --url) URL="$2"; shift 2;; *) echo "Unbekannte Option $1"; exit 1;;
  esac
done
[ "$(id -u)" = 0 ] || { echo "Bitte mit sudo ausführen."; exit 1; }
OS="$(uname -s)"
TTY=/dev/tty   # bei 'curl | bash' ist stdin die Pipe, Eingaben kommen vom Terminal
ask() { local a; read -r -p "$1" a <"$TTY"; printf '%s' "$a"; }

echo; echo "=== IDA Station: SD-Karte beschreiben ==="; echo

# 1) Karte wählen (nur Wechseldatenträger, nie die Systemplatte)
declare -a DEVS=()
if [ "$OS" = Darwin ]; then
  for d in $(diskutil list external physical | awk '/^\/dev\/disk/{print $1}'); do DEVS+=("$d"); done
  show() { diskutil info "$1" | awk -F': *' '/Media Name|Disk Size/{printf "%s  ", $2}'; }
else
  while read -r name size rm tran type; do
    [ "$type" = disk ] || continue
    [ "$rm" = 1 ] || [ "$tran" = usb ] || continue
    # nie ein Laufwerk, auf dem / oder /boot liegt
    if lsblk -nro MOUNTPOINT "/dev/$name" | grep -qE '^(/|/boot|/boot/efi)$'; then continue; fi
    DEVS+=("/dev/$name")
  done < <(lsblk -dnro NAME,SIZE,RM,TRAN,TYPE)
  show() { lsblk -dno SIZE,MODEL "$1" | xargs; }
fi
[ "${#DEVS[@]}" -gt 0 ] || { echo "Keine SD-Karte gefunden. Karte einstecken und noch einmal ausführen."; exit 1; }
echo "Gefundene Laufwerke:"
i=1; for d in "${DEVS[@]}"; do echo "  [$i]  $d  $(show "$d")"; i=$((i+1)); done
N="$(ask $'\nNummer der SD-Karte: ')"
case "$N" in ''|*[!0-9]*) echo "Ungültig. Es wurde nichts verändert."; exit 1;; esac
[ "$N" -ge 1 ] && [ "$N" -le "${#DEVS[@]}" ] || { echo "Ungültig. Es wurde nichts verändert."; exit 1; }
DEV="${DEVS[$((N-1))]}"

# 2) Einstellungen
[ -n "$SSID" ] || SSID="$(ask 'WLAN-Name (leer = später auf der Verwaltungsseite einstellen): ')"
PASS=""
if [ -n "$SSID" ]; then read -r -s -p "WLAN-Passwort (leer = offenes Netz): " PASS <"$TTY"; echo; fi

echo; echo "ACHTUNG: $DEV ($(show "$DEV")) wird komplett gelöscht."
[ "$(ask 'Zum Bestätigen JA eintippen: ')" = JA ] || { echo "Abgebrochen. Es wurde nichts verändert."; exit 0; }

# 3) Laden und schreiben
if [ "$OS" = Darwin ]; then diskutil unmountDisk "$DEV" >/dev/null; RAW="${DEV/disk/rdisk}"; else
  for p in $(lsblk -nro MOUNTPOINT "$DEV" | grep -v '^$' || true); do umount "$p" || true; done; RAW="$DEV"; fi
echo; echo "Lade und schreibe das Image ..."
BS=4M; [ "$OS" = Darwin ] && BS=4m
curl -L --fail -# "$URL" | gunzip | dd of="$RAW" bs="$BS"
sync

# 4) Einstellungen auf die Boot-Partition
json() { printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'; }
SETUP="{\"hostname\":\"$(json "$HOST")\",\"ssid\":\"$(json "$SSID")\",\"password\":\"$(json "$PASS")\",\"country\":\"$(echo "$COUNTRY" | tr a-z A-Z)\",\"room\":\"$(json "$ROOM")\"$([ -n "${BSERVER:-}" ] && printf ',\"server\":\"%s\"' "$(json "$BSERVER")")$([ -n "${BTOKEN:-}" ] && printf ',\"token\":\"%s\"' "$(json "$BTOKEN")")}"
echo "Lege die Einstellungen auf die Karte ..."
if [ "$OS" = Darwin ]; then
  sleep 3; diskutil mountDisk "$DEV" >/dev/null || true; sleep 2
  MP="$(diskutil info "${DEV}s1" | awk -F': *' '/Mount Point/{print $2}')"
  [ -n "$MP" ] || { echo "Boot-Partition nicht gefunden. Karte neu einstecken und ida-setup.json von Hand anlegen."; exit 1; }
  printf '%s' "$SETUP" > "$MP/ida-setup.json"; sync; diskutil eject "$DEV" >/dev/null || true
else
  partprobe "$DEV" 2>/dev/null || true; sleep 3
  P1="${DEV}1"; case "$DEV" in *[0-9]) P1="${DEV}p1";; esac
  MP="$(mktemp -d)"; mount "$P1" "$MP"
  printf '%s' "$SETUP" > "$MP/ida-setup.json"; sync; umount "$MP"; rmdir "$MP"
  command -v eject >/dev/null && eject "$DEV" 2>/dev/null || true
fi
echo; echo "Fertig. Karte entfernen, in den Pi stecken, Display und Strom anschließen."
echo "Nach 1-2 Minuten zeigt das Display die Uhr und die Adresse der Verwaltungsseite (http://$HOST.local:8081)."
