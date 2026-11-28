#!/bin/sh
# Installs or upgrades the Halite CI/CD control plane on this server. Run as root from an
# unpacked release:
#
#   sudo ./install-cicd.sh [--admin LOGIN] [--binary PATH] [--no-start]
#
#   --admin LOGIN  create the first admin and print their setup link
#   --binary PATH  the halite-cicd binary to install (default: ./halite-cicd next to this script)
#   --no-start     install and enable, but don't start or restart the service
#
# Safe to run again: an upgrade replaces the binary and the unit, keeps the configuration
# and data, and restarts the service.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
binary="$here/halite-cicd"
admin=""
start=1
user=halite-cicd
config=/etc/halite-cicd/config.toml

die() { printf 'install-cicd.sh: %s\n' "$*" >&2; exit 1; }
say() { printf '%s\n' "$*"; }

while [ $# -gt 0 ]; do
  case $1 in
    --admin) [ $# -ge 2 ] || die "--admin needs a login"; admin=$2; shift ;;
    --binary) [ $# -ge 2 ] || die "--binary needs a path"; binary=$2; shift ;;
    --no-start) start=0 ;;
    -h|--help) sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) die "unknown option $1 (see --help)" ;;
  esac
  shift
done

[ "$(id -u)" = 0 ] || die "run as root (sudo ./install-cicd.sh ...)"
[ -x "$binary" ] || die "no executable halite-cicd binary at $binary"
version=$("$binary" --version) || die "$binary doesn't run on this machine (wrong architecture?)"
# Reading version lists from registries over HTTPS needs the system's CA certificates.
if [ ! -e /etc/ssl/certs/ca-certificates.crt ] && [ ! -e /etc/pki/tls/certs/ca-bundle.crt ]; then
    printf 'install-cicd.sh: warning: no system CA certificates found; install the ca-certificates package or versions from registries cannot be read\n' >&2
fi

if ! id -u "$user" >/dev/null 2>&1; then
  useradd --system --no-create-home --home-dir /var/lib/halite-cicd --shell /usr/sbin/nologin "$user"
  say "created system user $user"
fi

install -m 0755 -o root -g root "$binary" /usr/local/bin/halite-cicd.new
mv -f /usr/local/bin/halite-cicd.new /usr/local/bin/halite-cicd
say "installed /usr/local/bin/halite-cicd ($version)"

# Data: owned by the service user (systemd's StateDirectory keeps it so).
install -d -m 0700 -o "$user" -g "$user" /var/lib/halite-cicd
chown "$user:$user" /var/lib/halite-cicd

# Configuration: root-owned, readable by the service's group, never overwritten.
install -d -m 0750 -o root -g "$user" /etc/halite-cicd
if [ ! -e "$config" ]; then
  install -m 0640 -o root -g "$user" "$here/cicd.config.example.toml" "$config"
  say "wrote $config from the example: set public_url and agents.address before starting"
else
  say "kept the existing $config"
fi
chgrp -R "$user" /etc/halite-cicd
chmod -R g-w,o-rwx /etc/halite-cicd

install -m 0644 -o root -g root "$here/halite-cicd.service" /etc/systemd/system/halite-cicd.service.new
mv -f /etc/systemd/system/halite-cicd.service.new /etc/systemd/system/halite-cicd.service
say "installed /etc/systemd/system/halite-cicd.service"
for unit in halite-cicd-backup.service halite-cicd-backup.timer; do
  install -m 0644 -o root -g root "$here/$unit" "/etc/systemd/system/$unit.new"
  mv -f "/etc/systemd/system/$unit.new" "/etc/systemd/system/$unit"
done
say "installed the daily backup timer (backups in /var/lib/halite-cicd/backups)"

as_service() { runuser -u "$user" -- /usr/local/bin/halite-cicd "$@"; }

if ! as_service check --config "$config"; then
  say "the configuration isn't usable yet (see above): fix $config, then run this script again"
  exit 0
fi
if [ -n "$admin" ]; then
  as_service user add "$admin" --role admin --config "$config"
fi

if [ -d /run/systemd/system ]; then
  systemctl daemon-reload
  systemctl enable halite-cicd >/dev/null 2>&1
  systemctl enable --now halite-cicd-backup.timer >/dev/null 2>&1
  if [ "$start" = 1 ]; then
    if systemctl is-active --quiet halite-cicd; then systemctl restart halite-cicd; else systemctl start halite-cicd; fi
    say "halite-cicd is running: journalctl -u halite-cicd -f"
  fi
else
  say "systemd isn't running here: not enabling or starting the service"
fi
port=$(sed -n 's/^listen = "[^"]*:\([0-9]*\)".*/\1/p' "$config" | tail -1)
say ""
say "Remember: open the agent port${port:+ ($port)} in the firewall only to your agents' addresses (IPv4 and IPv6)."
say "Admin commands run as the service user, e.g.:"
say "  sudo -u $user halite-cicd agent add <server> --config $config"
say "Backups run daily into /var/lib/halite-cicd/backups; copy them off this server too, encrypted"
say "(each holds the CA key and secret.key)."
