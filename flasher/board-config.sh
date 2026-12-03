#!/bin/sh
# Vorgaben für die Einstellungs-Karte der Seite (Server-Adresse, Schlüssel) aus Umgebungsvariablen.
# Wird beim Start geschrieben, nie ins Image gebaut: das Image ist öffentlich, der Schlüssel nicht.
# Ohne BOARD_SERVER/BOARD_TOKEN bleiben die Felder auf der Seite leer.
set -e
esc() { printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'; }
printf '{"server":"%s","token":"%s"}\n' "$(esc "${BOARD_SERVER:-}")" "$(esc "${BOARD_TOKEN:-}")" \
  > /usr/share/nginx/html/board-config.json
echo "board-config.sh: Vorgaben geschrieben (Server: ${BOARD_SERVER:-leer}, Schlüssel: $([ -n "${BOARD_TOKEN:-}" ] && echo gesetzt || echo leer))"
