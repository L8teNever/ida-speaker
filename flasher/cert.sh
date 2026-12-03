#!/bin/sh
# Selbstsigniertes Zertifikat beim ersten Start anlegen (für https im Heimnetz, Browser warnt einmal)
set -e
dir=/etc/nginx/certs
if [ ! -f "$dir/flasher.crt" ]; then
  mkdir -p "$dir"
  openssl req -x509 -nodes -newkey rsa:2048 -days 3650 -subj "/CN=ida-board-flasher" \
    -keyout "$dir/flasher.key" -out "$dir/flasher.crt" >/dev/null 2>&1
  echo "cert.sh: selbstsigniertes Zertifikat angelegt"
fi
