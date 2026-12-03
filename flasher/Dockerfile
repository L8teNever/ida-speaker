# Flash-Seite fürs IDA Board: statische Seite + passende Firmware, ausgeliefert von nginx.
# Die Firmware-Teile liegen vor dem Bauen in site/fw/ (pack-firmware.sh, macht die CI).
FROM nginx:1.29-alpine
RUN apk add --no-cache openssl && rm /etc/nginx/conf.d/default.conf
COPY nginx.conf /etc/nginx/conf.d/flasher.conf
COPY cert.sh /docker-entrypoint.d/05-cert.sh
COPY board-config.sh /docker-entrypoint.d/06-board-config.sh
COPY site/ /usr/share/nginx/html/
RUN test -f /usr/share/nginx/html/fw/flasher_args.json || (echo "site/fw fehlt: erst pack-firmware.sh" && false)
EXPOSE 80 443
