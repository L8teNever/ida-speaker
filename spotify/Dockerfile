# syntax=docker/dockerfile:1
# Spotify-Player für den ida-server: pro Raum ein Chrome mit Spotifys Web-Player, der Ton geht als PCM zum Server.
# Nur amd64: Googles Chrome (mit Widevine) gibt es für Linux/arm64 nicht. Chrome selbst kommt nicht ins Image,
# player.sh lädt es beim Start von Google (darf man nicht weitergeben); hier sind nur die Bibliotheken dafür.
FROM debian:trixie-slim
RUN set -eux; apt-get update; \
    apt-get install -y --no-install-recommends ca-certificates curl tini socat pulseaudio pulseaudio-utils; \
    curl -fsSL -o /tmp/chrome.deb https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb; \
    apt-get satisfy -y --no-install-recommends "$(dpkg-deb -f /tmp/chrome.deb Depends)"; \
    rm -rf /tmp/chrome.deb /var/lib/apt/lists/*; \
    useradd -m player; install -d -o player /data
COPY player.sh /usr/local/bin/player.sh
RUN chmod 755 /usr/local/bin/player.sh
USER player
VOLUME /data
ENTRYPOINT ["/usr/bin/tini", "-g", "--", "/usr/local/bin/player.sh"]
