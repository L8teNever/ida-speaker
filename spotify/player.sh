#!/bin/bash
# Startet pro Raum einen Chrome mit der Player-Seite des ida-servers und schickt dessen Ton dorthin zurück.
# Welche Räume laufen sollen, sagt der Server (/rooms): nur, wenn Spotify in IDA angemeldet ist.
SERVER=${PLAYER_SERVER:-ida-server:8090}
URL=http://127.0.0.1:8090   # Spotify verlangt https oder localhost, darum die Weiterleitung per socat
CHROME=/data/chrome/opt/google/chrome/chrome
export XDG_RUNTIME_DIR=/tmp/run PULSE_SERVER=unix:/tmp/run/pa

# Ein Raum: eigene virtuelle Soundkarte, Ton-Upload und Chrome (als eigene Prozessgruppe gestartet)
if [ "$1" = room ]; then
  id=$2
  pactl list short sinks | grep -qw "r_$id" || pactl load-module module-null-sink sink_name="r_$id" rate=44100 channels=2 >/dev/null
  while :; do
    parec -d "r_$id.monitor" --format=s16le --rate=16000 --channels=1 --latency-msec=40 \
      | curl -sS -o /dev/null -X POST -H "Content-Type: application/octet-stream" -H "Expect:" -T - "$URL/player/$id/audio"
    sleep 2
  done &
  rm -rf "/tmp/chrome-$id"
  PULSE_SINK="r_$id" "$CHROME" --headless=new --no-sandbox --disable-gpu --disable-dev-shm-usage --no-first-run \
    --autoplay-policy=no-user-gesture-required --disable-background-timer-throttling --disable-renderer-backgrounding \
    --user-data-dir="/tmp/chrome-$id" "$URL/player/$id" >/dev/null 2>&1
  exit
fi

fetch_chrome() {
  echo "Lade Chrome …"
  local t; t=$(mktemp -d -p /data) || return 1
  curl -fsSL -o "$t/c.deb" https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb \
    && dpkg-deb -x "$t/c.deb" "$t/new" && rm -rf /data/chrome && mv "$t/new" /data/chrome && touch /data/chrome
  local ok=$?
  rm -rf "$t"
  return $ok
}

mkdir -p "$XDG_RUNTIME_DIR" && chmod 700 "$XDG_RUNTIME_DIR"
rm -f "$XDG_RUNTIME_DIR/pa"
pulseaudio -n --daemonize=yes --exit-idle-time=-1 --use-pid-file=no \
  -L "module-native-protocol-unix socket=$XDG_RUNTIME_DIR/pa auth-anonymous=1" || exit 1
socat TCP-LISTEN:8090,bind=127.0.0.1,fork,reuseaddr "TCP:$SERVER" 2>/dev/null &

declare -A pid bad
stop() { kill -- "-${pid[$1]}" 2>/dev/null; unset "pid[$1]" "bad[$1]"; }

while :; do
  if list=$(curl -fsS -m 30 "$URL/rooms" 2>/dev/null); then
    for id in "${!pid[@]}"; do grep -q "^$id " <<<"$list" || { echo "$id: aus"; stop "$id"; }; done
    while read -r id up; do
      [ -n "$id" ] || continue
      # Chrome beendet oder 90 s lang nicht beim Server gemeldet: neu starten
      if [ -n "${pid[$id]}" ]; then
        if [ "$up" = 1 ]; then bad[$id]=0; else bad[$id]=$((${bad[$id]:-0} + 1)); fi
        if ! kill -0 "${pid[$id]}" 2>/dev/null || [ "${bad[$id]}" -gt 18 ]; then echo "$id: Neustart"; stop "$id"; fi
      fi
      if [ -z "${pid[$id]}" ]; then
        # Einmal im Monat frisch, solange gerade kein anderer Raum damit läuft
        if [ ! -x "$CHROME" ] || { [ ${#pid[@]} = 0 ] && [ -n "$(find /data/chrome -maxdepth 0 -mtime +30)" ]; }; then
          fetch_chrome || [ -x "$CHROME" ] || { echo "Chrome lädt nicht"; sleep 30; break; }
        fi
        setsid "$0" room "$id" &
        pid[$id]=$!
        bad[$id]=0
        echo "$id: an"
      fi
    done <<<"$list"
  fi
  sleep 5
done
