#!/bin/sh
# Legt die Firmware-Teile für die Flash-Seite ab: pack-firmware.sh <firmware/build> <Ziel, z. B. flasher/site/fw> [Version]
set -eu
build="$1"; out="$2"; version="${3:-}"
[ -f "$build/flasher_args.json" ] || { echo "kein $build/flasher_args.json – erst idf.py build" >&2; exit 1; }
rm -rf "$out"; mkdir -p "$out"
cp "$build/flasher_args.json" "$out/"
# alle Dateien aus flash_files mit ihrem relativen Pfad kopieren
python3 -I -c 'import json,sys; print("\n".join(json.load(open(sys.argv[1]))["flash_files"].values()))' "$build/flasher_args.json" |
while read -r f; do
  mkdir -p "$out/$(dirname "$f")"
  cp "$build/$f" "$out/$f"
done
if [ -z "$version" ]; then
  version=$(cat "$(dirname "$build")/version.txt" 2>/dev/null || echo "?")
fi
printf '%s\n' "$version" > "$out/version.txt"
echo "Firmware $version nach $out gepackt"
