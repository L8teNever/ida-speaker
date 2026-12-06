#!/bin/bash
# Baut das SD-Karten-Image der IDA Station aus dem offiziellen Raspberry Pi OS Lite (arm64).
# Läuft als root auf einem arm64-Runner (GitHub Actions, ubuntu-24.04-arm), ohne qemu: chroot ist nativ.
#   build-image.sh <pi-station-binary> <espflash-binary> <ausgabeordner>
set -euo pipefail

BIN="$(realpath "$1")"; ESPFLASH="$(realpath "$2")"; OUT="$(realpath -m "$3")"
HERE="$(cd "$(dirname "$0")" && pwd)"
# Bookworm festgenagelt: dort gibt es den Ersteinrichtungs-Ablauf mit festem Benutzer (Trixie nutzt cloud-init)
BASE_URL="${BASE_URL:-https://downloads.raspberrypi.com/raspios_lite_arm64/images/raspios_lite_arm64-2025-05-13/2025-05-13-raspios-bookworm-arm64-lite.img.xz}"
WORK="$(mktemp -d)"; MNT="$WORK/mnt"; mkdir -p "$MNT" "$OUT"
LOOP=""
cleanup() {
  set +e
  for m in dev/pts dev proc sys run boot/firmware ""; do mountpoint -q "$MNT/$m" && umount -l "$MNT/$m"; done
  [ -n "$LOOP" ] && losetup -d "$LOOP"
}
trap cleanup EXIT

echo "› Raspberry Pi OS Lite laden"
curl -fL --retry 3 -o "$WORK/os.img.xz" "$BASE_URL"
xz -d "$WORK/os.img.xz"
IMG="$WORK/os.img"

echo "› Image vergrößern (Platz für Pakete)"
truncate -s +1200M "$IMG"
LOOP=$(losetup -fP --show "$IMG")
parted -s "$LOOP" resizepart 2 100%
e2fsck -fy "${LOOP}p2" || true
resize2fs "${LOOP}p2"

mount "${LOOP}p2" "$MNT"
mount "${LOOP}p1" "$MNT/boot/firmware"
mount -t proc proc "$MNT/proc"; mount --rbind /sys "$MNT/sys"; mount --rbind /dev "$MNT/dev"; mount --bind /run "$MNT/run"
cp /etc/resolv.conf "$MNT/etc/resolv.conf.build"
mv -f "$MNT/etc/resolv.conf" "$MNT/etc/resolv.conf.orig" 2>/dev/null || true
cp /etc/resolv.conf "$MNT/etc/resolv.conf"

echo "› Dateien einspielen"
install -m 755 "$BIN" "$MNT/usr/local/bin/pi-station"
install -m 755 "$ESPFLASH" "$MNT/usr/local/bin/espflash"
cp -a "$HERE/rootfs/." "$MNT/"
echo "IDA Station" > "$MNT/etc/ida-image"

echo "› Pakete installieren"
chroot "$MNT" /bin/bash -euxc '
export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends jq curl ca-certificates network-manager
# Benutzer: gibt es schon einen mit UID 1000 (Raspberry Pi OS legt je nach Stand "pi" an), umbenennen; sonst neu anlegen.
getent passwd 1000 || true
systemctl list-unit-files | grep -iE "userconf|firstboot|piwiz|init_resize" || true
if getent passwd 1000 >/dev/null; then
  OLD=$(getent passwd 1000 | cut -d: -f1)
  [ "$OLD" = ida ] || { usermod -l ida -d /home/ida -m "$OLD" && groupmod -n ida "$OLD" 2>/dev/null || true; }
else
  useradd -m -u 1000 -G sudo,video,input,plugdev,dialout,netdev ida
fi
passwd -l ida || true
# Ersteinrichtungs-Assistent aus: er würde auf dem Display nach einem Benutzer fragen
rm -f /etc/ssh/sshd_config.d/rename_user.conf
for u in userconf-pi.service userconf.service piwiz.service; do systemctl mask "$u" 2>/dev/null || true; done
rm -f /usr/lib/userconf-pi/userconf 2>/dev/null || true
# Zeitzone (die Uhr zeigt Ortszeit)
ln -sf /usr/share/zoneinfo/Europe/Berlin /etc/localtime
echo Europe/Berlin > /etc/timezone
mkdir -p /var/lib/ida /etc/ida /var/log/journal  # Log bleibt über Neustarts (journald.conf.d/ida.conf)
systemctl enable pi-station.service ida-wifi-keep.service ida-setup.service ida-firstboot.service NetworkManager.service
systemctl disable getty@tty1.service || true
apt-get clean
rm -rf /var/lib/apt/lists/*
'

echo "› Aufräumen"
mv -f "$MNT/etc/resolv.conf.orig" "$MNT/etc/resolv.conf" 2>/dev/null || true
rm -f "$MNT/etc/resolv.conf.build"
# Konsole leise und ohne Cursor/Bildschirmabschaltung, damit das Display nur Uhr und Rand zeigt
CMD="$MNT/boot/firmware/cmdline.txt"
grep -q consoleblank "$CMD" || sed -i '1 s/$/ consoleblank=0 vt.global_cursor_default=0 quiet loglevel=3 logo.nologo/' "$CMD"
INIT=systemd
sync
cleanup; trap - EXIT; LOOP=""

echo "› Packen"
NAME=ida-station
EXTRACT_SIZE=$(stat -c %s "$IMG")
EXTRACT_SHA=$(sha256sum "$IMG" | cut -d' ' -f1)
xz -T0 -6 -c "$IMG" > "$OUT/$NAME.img.xz"
gzip -6 -c "$IMG" > "$OUT/$NAME.img.gz"   # für den Windows-PC (PowerShell kann gzip, aber kein xz)
DL_SIZE=$(stat -c %s "$OUT/$NAME.img.xz")
SHA=$(sha256sum "$OUT/$NAME.img.xz" | cut -d' ' -f1)
echo "$SHA  $NAME.img.xz" > "$OUT/$NAME.img.xz.sha256"
cat > "$OUT/os-list.json" <<JSON
{
  "os_list": [
    {
      "name": "IDA Station",
      "description": "Raum-Station für IDA: Display, Verwaltungsseite, Board flashen, ida-connect",
      "url": "https://github.com/${GITHUB_REPOSITORY:-L8teNever/ida-speaker}/releases/download/pi-latest/$NAME.img.xz",
      "extract_size": $EXTRACT_SIZE,
      "extract_sha256": "$EXTRACT_SHA",
      "image_download_size": $DL_SIZE,
      "release_date": "$(date +%F)",
      "init_format": "$INIT",
      "devices": ["pi3-64bit", "pi4-64bit", "pi5-64bit"]
    }
  ]
}
JSON
echo "Fertig: $OUT ($(du -h "$OUT/$NAME.img.xz" | cut -f1), init_format=$INIT)"
