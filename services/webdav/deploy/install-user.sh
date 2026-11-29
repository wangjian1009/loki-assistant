#!/bin/sh
set -eu
umask 077

if [ "$#" -lt 2 ] || [ "$#" -gt 4 ]; then
    printf '%s\n' '用法为 install-user.sh <Linux 二进制> <relay URL> [HTTP 端口] [公网 IP]，从标准输入读取 relay token' >&2
    exit 2
fi
webdav_port=${3:-47322}
case "$webdav_port" in
    *[!0-9]*|??????*) printf '%s\n' 'HTTP 端口须为 1 至 65535。' >&2; exit 2 ;;
esac
if [ "$webdav_port" -lt 1 ] || [ "$webdav_port" -gt 65535 ]; then
    printf '%s\n' 'HTTP 端口须为 1 至 65535。' >&2
    exit 2
fi
webdav_port=$(printf '%s\n' "$webdav_port" | sed 's/^0*//')
webdav_public_ip=${4:-}
case "$webdav_public_ip" in
    *[!0-9a-fA-F:.]*) printf '%s\n' '公网 IP 须为 IPv4 或 IPv6 地址。' >&2; exit 2 ;;
esac

webdav_bin="$HOME/.local/lib/loki-webdav"
webdav_config="$HOME/.config/loki-webdav"
webdav_unit="$HOME/.config/systemd/user"
webdav_source=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
mkdir -p "$webdav_bin" "$webdav_config" "$webdav_unit"
case "$2" in
    https://*|http://*) ;;
    *) printf '%s\n' '请输入 HTTP(S) relay URL。' >&2; exit 2 ;;
esac
IFS= read -r webdav_token || [ -n "$webdav_token" ]
if [ -z "$webdav_token" ]; then
    printf '%s\n' '缺少 relay token。' >&2
    exit 2
fi
webdav_staged=$(mktemp -d "$webdav_bin/.install.XXXXXX")
trap 'rm -rf "$webdav_staged"' EXIT
printf '%s\n%s\n' "$2" "$webdav_token" > "$webdav_staged/relay.conf"
unset webdav_token
if [ -f "$webdav_config/relay.conf" ]; then
    cp -p "$webdav_config/relay.conf" "$webdav_staged/previous.conf"
fi
install -m 700 "$1" "$webdav_staged/loki-webdav"
sed "s/127\.0\.0\.1:47322/127.0.0.1:$webdav_port${webdav_public_ip:+ $webdav_public_ip}/" \
    "$webdav_source/loki-webdav.service" > "$webdav_staged/loki-webdav.service"
if [ -e "$webdav_unit/loki-webdav.service" ]; then
    cp -p "$webdav_unit/loki-webdav.service" "$webdav_staged/previous.service"
fi
install -m 644 "$webdav_staged/loki-webdav.service" "$webdav_unit/loki-webdav.service"
systemctl --user daemon-reload

if [ -e "$webdav_bin/loki-webdav" ]; then
    cp -p "$webdav_bin/loki-webdav" "$webdav_staged/previous"
fi
install -m 600 "$webdav_staged/relay.conf" "$webdav_config/.relay.conf.new"
mv -f "$webdav_config/.relay.conf.new" "$webdav_config/relay.conf"
mv -f "$webdav_staged/loki-webdav" "$webdav_bin/loki-webdav"
if systemctl --user restart loki-webdav.service; then
    for webdav_attempt in 1 2 3 4 5 6 7 8 9 10; do
        if curl -fs --max-time 2 "http://127.0.0.1:$webdav_port/healthz" >/dev/null &&
            systemctl --user is-active --quiet loki-webdav.service; then
            if systemctl --user enable loki-webdav.service; then
                exit 0
            fi
            break
        fi
        sleep 1
    done
fi
systemctl --user stop loki-webdav.service || :
if [ -f "$webdav_staged/previous.conf" ]; then
    install -m 600 "$webdav_staged/previous.conf" "$webdav_config/relay.conf"
else
    rm -f "$webdav_config/relay.conf"
fi
if [ -f "$webdav_staged/previous.service" ]; then
    install -m 644 "$webdav_staged/previous.service" "$webdav_unit/loki-webdav.service"
else
    rm -f "$webdav_unit/loki-webdav.service"
fi
systemctl --user daemon-reload
if [ -f "$webdav_staged/previous" ]; then
    mv -f "$webdav_staged/previous" "$webdav_bin/loki-webdav"
else
    rm -f "$webdav_bin/loki-webdav"
fi
if [ -f "$webdav_staged/previous.service" ] && [ -f "$webdav_bin/loki-webdav" ]; then
    systemctl --user restart loki-webdav.service
fi
printf '%s\n' 'WebDAV 本机健康检查失败。' >&2
exit 1
