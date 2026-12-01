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
#
# The database lives in the local PostgreSQL (install it first; Debian: apt install
# postgresql). For the default database_url the script creates the halite-cicd role and the
# halite_cicd database. An installation from before PostgreSQL (data in
# /var/lib/halite-cicd/halite.db) is moved across once, with the service stopped; the old
# file is kept as halite.db.pre-postgres.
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
    -h|--help) sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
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

# PostgreSQL, for the default database_url (peer authentication over the local socket: the
# system user is the role, no password). The audit log is kept out of the control plane's
# own reach: halite_cicd_owner owns the database, its schema and the audit log, and the
# control plane may only read and add entries there (halite-cicd db-setup-sql shows the SQL).
default_url="postgres:///halite_cicd?host=/run/postgresql"
db_url=$(sed -n 's/^database_url *= *"\(.*\)".*/\1/p' "$config" | tail -1)
protected=0
if [ "${db_url:-$default_url}" = "$default_url" ]; then
  { command -v psql >/dev/null 2>&1 && id -u postgres >/dev/null 2>&1; } \
    || die "PostgreSQL isn't installed: install it first (Debian: apt install postgresql), then run this script again"
  if [ -d /run/systemd/system ]; then systemctl start postgresql; fi
  as_superuser() { (cd / && runuser -u postgres -- psql -X -q -v ON_ERROR_STOP=1 -d postgres); }
  /usr/local/bin/halite-cicd db-setup-sql | as_superuser >/dev/null
  say "PostgreSQL: the halite-cicd and halite_cicd_owner roles and the halite_cicd database are ready"
  protected=1
else
  say "database_url is set in $config: using that database as configured (create it beforehand)"
fi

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
# Before PostgreSQL the data was in an SQLite file: move it across once, service stopped.
old_db=/var/lib/halite-cicd/halite.db
if [ -f "$old_db" ]; then
  if [ -d /run/systemd/system ] && systemctl is-active --quiet halite-cicd; then
    systemctl stop halite-cicd
    say "stopped halite-cicd to move its data"
  fi
  say "moving the data from $old_db (SQLite) into PostgreSQL..."
  as_service migrate-from-sqlite "$old_db" --config "$config" \
    || die "moving the data failed (see above); $old_db is unchanged. To go back, install the previous release again."
  # Keep the old file (with its WAL files, renamed alike so SQLite still pairs them).
  for suffix in "" -wal -shm; do
    if [ -e "$old_db$suffix" ]; then mv "$old_db$suffix" "$old_db.pre-postgres$suffix"; fi
  done
  say "moved; the old database is kept as $old_db.pre-postgres (delete it once all is well)"
fi

# Migrations before the service (re)starts, then the audit log goes to its owner. (After
# the SQLite move above: the move writes the audit log's id sequence.)
as_service migrate --config "$config"
if [ "$protected" = 1 ]; then
  /usr/local/bin/halite-cicd db-protect-sql | as_superuser >/dev/null
  say "PostgreSQL: the audit log belongs to halite_cicd_owner (the control plane can only add entries)"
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
say "Restore a backup as root: sudo halite-cicd restore <backup dir> --config $config"
say "Backups run daily into /var/lib/halite-cicd/backups; copy them off this server too, encrypted"
say "(each holds the CA key and secret.key)."
