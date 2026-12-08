#!/bin/sh
# Installs or upgrades the Halite Deploy control plane on this server. Run as root from an
# unpacked release:
#
#   sudo ./install-deploy.sh [--admin LOGIN] [--binary PATH] [--no-start]
#
#   --admin LOGIN  create the first admin and print their setup link
#   --binary PATH  the halite-deploy binary to install (default: ./halite-deploy next to this script)
#   --no-start     install and enable, but don't start or restart the service
#
# Safe to run again: an upgrade replaces the binary and the unit, keeps the configuration
# and data, and restarts the service.
#
# A release with the pages (web/) also installs them as halite-deploy-web, with their own
# Node.js, on 127.0.0.1:3000 (PORT in /etc/halite-deploy/web.env). It makes the secret they
# share with the control plane (/etc/halite-deploy/frontend-secret) and sets
# web.frontend_secret_file in config.toml if it isn't set. In the Cloudflare Tunnel, route
# only these to that port: / (exact), /history, /jobs/{id}, /jobs/{id}/live and /_next/*.
# Everything else stays on the control plane: projects and servers keep their server-rendered
# pages, which take POSTs on the same paths, until the new ones can add and change them.
#
# The database lives in the local PostgreSQL (install it first; Debian: apt install
# postgresql). For the default database_url the script creates the halite-deploy role and the
# halite_deploy database. An installation from before PostgreSQL (data in
# /var/lib/halite-deploy/halite.db) is moved across once, with the service stopped; the old
# file is kept as halite.db.pre-postgres.
#
# An installation made under the product's old name, Halite CI/CD (/etc/halite-cicd), is
# moved across once first: its service is stopped and backed up, then the database and
# roles, the system user, /etc and /var/lib are renamed to halite-deploy, and the old
# configuration is kept as config.toml.before-rename. Set public_url and the other
# addresses in the moved config.toml yourself.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
binary="$here/halite-deploy"
admin=""
start=1
user=halite-deploy
config=/etc/halite-deploy/config.toml

die() { printf 'install-deploy.sh: %s\n' "$*" >&2; exit 1; }
say() { printf '%s\n' "$*"; }

while [ $# -gt 0 ]; do
  case $1 in
    --admin) [ $# -ge 2 ] || die "--admin needs a login"; admin=$2; shift ;;
    --binary) [ $# -ge 2 ] || die "--binary needs a path"; binary=$2; shift ;;
    --no-start) start=0 ;;
    -h|--help) awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"; exit 0 ;;
    *) die "unknown option $1 (see --help)" ;;
  esac
  shift
done

[ "$(id -u)" = 0 ] || die "run as root (sudo ./install-deploy.sh ...)"
[ -x "$binary" ] || die "no executable halite-deploy binary at $binary"
version=$("$binary" --version) || die "$binary doesn't run on this machine (wrong architecture?)"
# Reading version lists from registries over HTTPS needs the system's CA certificates.
if [ ! -e /etc/ssl/certs/ca-certificates.crt ] && [ ! -e /etc/pki/tls/certs/ca-bundle.crt ]; then
    printf 'install-deploy.sh: warning: no system CA certificates found; install the ca-certificates package or versions from registries cannot be read\n' >&2
fi

# Moving from Halite CI/CD (the old name), once. Everything is checked before anything
# changes, so a refusal leaves the old installation as it was.
move_from_cicd() {
  old=halite-cicd
  say "found a Halite CI/CD installation (/etc/$old): moving it to Halite Deploy..."
  [ ! -e /var/lib/halite-deploy ] || die "both /etc/$old and /var/lib/halite-deploy exist: move by hand"
  ! id -u "$user" >/dev/null 2>&1 || die "user $user already exists next to /etc/$old: move by hand"
  id -u "$old" >/dev/null 2>&1 || die "/etc/$old exists but its user $old doesn't: move by hand"
  old_url=$(sed -n 's/^database_url *= *"\(.*\)".*/\1/p' "/etc/$old/config.toml" | tail -1)
  rename_db=0
  if [ -z "$old_url" ] || [ "$old_url" = "postgres:///halite_cicd?host=/run/postgresql" ]; then
    rename_db=1
  fi
  if [ -d /run/systemd/system ]; then
    systemctl stop "$old-backup.timer" "$old" 2>/dev/null || true
    systemctl disable "$old" "$old-backup.timer" >/dev/null 2>&1 || true
    say "stopped and disabled $old"
  fi
  if [ -x "/usr/local/bin/$old" ]; then
    runuser -u "$old" -- "/usr/local/bin/$old" backup --config "/etc/$old/config.toml" \
      || die "the backup before moving failed (see above); nothing was moved. Start $old again with: systemctl enable --now $old $old-backup.timer"
    say "backed up into /var/lib/$old/backups (moves along to /var/lib/halite-deploy/backups)"
  fi
  if [ "$rename_db" = 1 ]; then
    if [ -d /run/systemd/system ]; then systemctl start postgresql; fi
    (cd / && runuser -u postgres -- psql -X -q -v ON_ERROR_STOP=1 -d postgres) <<'SQL'
SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = 'halite_cicd';
BEGIN;
ALTER DATABASE halite_cicd RENAME TO halite_deploy;
ALTER ROLE "halite-cicd" RENAME TO "halite-deploy";
ALTER ROLE halite_cicd_owner RENAME TO halite_deploy_owner;
COMMIT;
SQL
    say "PostgreSQL: renamed the database halite_cicd and its roles to halite_deploy, halite-deploy and halite_deploy_owner"
  else
    say "database_url is set to your own database: left as it is (rename it yourself if you like)"
  fi
  usermod -l "$user" -d /var/lib/halite-deploy "$old"
  groupmod -n "$user" "$old"
  mv "/etc/$old" /etc/halite-deploy
  if [ -d "/var/lib/$old" ]; then mv "/var/lib/$old" /var/lib/halite-deploy; fi
  cp -p "$config" "$config.before-rename"
  sed -i -e "s#/var/lib/$old#/var/lib/halite-deploy#g" -e "s#/etc/$old#/etc/halite-deploy#g" \
    -e 's#postgres:///halite_cicd?#postgres:///halite_deploy?#' -e "/^ *#/s#$old#halite-deploy#g" -e "/^ *#/s#Halite CI/CD#Halite Deploy#g" -e "/^ *#/s#cicd-#deploy-#g" "$config"
  if grep -q '^\[halite_id\]' "$config" && ! grep -q '^ *client_id *=' "$config"; then
    say "note: Halite ID's client_id now defaults to halite-deploy: register that client at Halite ID"
    say "      (see the [halite_id] comments in $config), or set client_id = \"$old\" to keep the old one"
  fi
  for unit in "$old.service" "$old-backup.service" "$old-backup.timer"; do
    rm -f "/etc/systemd/system/$unit"
  done
  if [ -e "/usr/local/bin/$old" ]; then mv -f "/usr/local/bin/$old" "/usr/local/bin/$old.before-rename"; fi
  say "moved to /etc/halite-deploy and /var/lib/halite-deploy (the old config is $config.before-rename)"
  say "now set public_url, hosts.address (and hosts.aliases) and halite_id in $config"
}
if [ -d /etc/halite-cicd ] && [ ! -e /etc/halite-deploy ]; then
  move_from_cicd
fi

if ! id -u "$user" >/dev/null 2>&1; then
  useradd --system --no-create-home --home-dir /var/lib/halite-deploy --shell /usr/sbin/nologin "$user"
  say "created system user $user"
fi

install -m 0755 -o root -g root "$binary" /usr/local/bin/halite-deploy.new
mv -f /usr/local/bin/halite-deploy.new /usr/local/bin/halite-deploy
say "installed /usr/local/bin/halite-deploy ($version)"

# Data: owned by the service user (systemd's StateDirectory keeps it so).
install -d -m 0700 -o "$user" -g "$user" /var/lib/halite-deploy
chown "$user:$user" /var/lib/halite-deploy

# Configuration: root-owned, readable by the service's group, never overwritten.
install -d -m 0750 -o root -g "$user" /etc/halite-deploy
if [ ! -e "$config" ]; then
  install -m 0640 -o root -g "$user" "$here/deploy.config.example.toml" "$config"
  say "wrote $config from the example: set public_url and hosts.address before starting"
else
  say "kept the existing $config"
fi
chgrp -R "$user" /etc/halite-deploy
chmod -R g-w,o-rwx /etc/halite-deploy

# PostgreSQL, for the default database_url (peer authentication over the local socket: the
# system user is the role, no password). The audit log is kept out of the control plane's
# own reach: halite_deploy_owner owns the database, its schema and the audit log, and the
# control plane may only read and add entries there (halite-deploy db-setup-sql shows the SQL).
default_url="postgres:///halite_deploy?host=/run/postgresql"
db_url=$(sed -n 's/^database_url *= *"\(.*\)".*/\1/p' "$config" | tail -1)
protected=0
if [ "${db_url:-$default_url}" = "$default_url" ]; then
  { command -v psql >/dev/null 2>&1 && id -u postgres >/dev/null 2>&1; } \
    || die "PostgreSQL isn't installed: install it first (Debian: apt install postgresql), then run this script again"
  if [ -d /run/systemd/system ]; then systemctl start postgresql; fi
  as_superuser() { (cd / && runuser -u postgres -- psql -X -q -v ON_ERROR_STOP=1 -d postgres); }
  /usr/local/bin/halite-deploy db-setup-sql | as_superuser >/dev/null
  say "PostgreSQL: the halite-deploy and halite_deploy_owner roles and the halite_deploy database are ready"
  protected=1
else
  say "database_url is set in $config: using that database as configured (create it beforehand)"
fi

install -m 0644 -o root -g root "$here/halite-deploy.service" /etc/systemd/system/halite-deploy.service.new
mv -f /etc/systemd/system/halite-deploy.service.new /etc/systemd/system/halite-deploy.service
say "installed /etc/systemd/system/halite-deploy.service"
for unit in halite-deploy-backup.service halite-deploy-backup.timer; do
  install -m 0644 -o root -g root "$here/$unit" "/etc/systemd/system/$unit.new"
  mv -f "/etc/systemd/system/$unit.new" "/etc/systemd/system/$unit"
done
say "installed the daily backup timer (backups in /var/lib/halite-deploy/backups)"

# The pages (Next.js, D57), when the release carries them: the app and its bundled Node.js in
# /usr/local/lib/halite-deploy-web, a system user of their own, and the secret the control
# plane checks when the pages read its API for someone.
web=0
if [ -f "$here/web/app/server.js" ] && [ -x "$here/web/node/bin/node" ]; then
  web=1
  web_user=halite-deploy-web
  if ! id -u "$web_user" >/dev/null 2>&1; then
    useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin "$web_user"
    say "created system user $web_user"
  fi
  "$here/web/node/bin/node" --version >/dev/null || die "the bundled Node.js doesn't run on this machine (wrong architecture?)"
  lib=/usr/local/lib/halite-deploy-web
  rm -rf "$lib.new"
  mkdir -p "$lib.new"
  cp -a "$here/web/app" "$here/web/node" "$lib.new/"
  ln -s /var/cache/halite-deploy-web "$lib.new/app/.next/cache"
  chown -R root:root "$lib.new"
  chmod -R u=rwX,go=rX "$lib.new"
  rm -rf "$lib.old"
  if [ -e "$lib" ]; then mv "$lib" "$lib.old"; fi
  mv "$lib.new" "$lib"
  rm -rf "$lib.old"
  say "installed $lib (Node.js $("$lib/node/bin/node" --version))"

  secret=/etc/halite-deploy/frontend-secret
  if [ ! -s "$secret" ]; then
    (umask 0027 && head -c 36 /dev/urandom | base64 | tr -d '\n=' > "$secret")
    say "made the pages' shared secret in $secret"
  fi
  # Readable by root and the control plane's group ($user, halite-deploy), which opens it
  # itself; the pages' service gets it from systemd (LoadCredential, read as root).
  chown root:"$user" "$secret"
  chmod 0640 "$secret"
  if ! grep -q '^ *frontend_secret_file *=' "$config"; then
    grep -q '^\[web\]' "$config" || die "$config has no [web] section: add one (see $here/deploy.config.example.toml), then run this script again"
    sed -i "/^\[web\]/a frontend_secret_file = \"$secret\"" "$config"
    grep -q '^ *frontend_secret_file *=' "$config" || die "couldn't set web.frontend_secret_file in $config: set it to \"$secret\" yourself"
    say "set web.frontend_secret_file in $config"
  fi

  # The pages' settings, from the control plane's [web] section (rewritten on every install;
  # PORT is kept if you changed it).
  section() { awk -v want="$1" '/^\[/{in_s=($0=="["want"]")} in_s' "$config"; }
  web_listen=$(section web | sed -n 's/^ *listen *= *"\(.*\)".*/\1/p' | head -1)
  public_url=$(section web | sed -n 's/^ *public_url *= *"\(.*\)".*/\1/p' | head -1)
  api_port=${web_listen##*:}
  case $web_listen in "[::1]:"*) api_host="[::1]" ;; *) api_host=127.0.0.1 ;; esac
  port=3000
  if [ -f /etc/halite-deploy/web.env ]; then
    kept=$(sed -n 's/^PORT=\([0-9]*\)$/\1/p' /etc/halite-deploy/web.env)
    port=${kept:-3000}
  fi
  case $public_url in https://*) cookie=__Host-halite ;; *) cookie=halite ;; esac
  (umask 0027 && cat > /etc/halite-deploy/web.env <<ENV
# Written by install-deploy.sh from $config; rewritten on every install (PORT is kept).
HALITE_API_URL=http://$api_host:$api_port
HALITE_PUBLIC_URL=$public_url
HALITE_SESSION_COOKIE=$cookie
HOSTNAME=127.0.0.1
PORT=$port
ENV
  )
  install -m 0644 -o root -g root "$here/halite-deploy-web.service" /etc/systemd/system/halite-deploy-web.service.new
  mv -f /etc/systemd/system/halite-deploy-web.service.new /etc/systemd/system/halite-deploy-web.service
  say "installed /etc/systemd/system/halite-deploy-web.service (pages on 127.0.0.1:$port)"
fi

as_service() { runuser -u "$user" -- /usr/local/bin/halite-deploy "$@"; }

if ! as_service check --config "$config"; then
  say "the configuration isn't usable yet (see above): fix $config, then run this script again"
  exit 0
fi
# Before PostgreSQL the data was in an SQLite file: move it across once, service stopped.
old_db=/var/lib/halite-deploy/halite.db
if [ -f "$old_db" ]; then
  if [ -d /run/systemd/system ] && systemctl is-active --quiet halite-deploy; then
    systemctl stop halite-deploy
    say "stopped halite-deploy to move its data"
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
  /usr/local/bin/halite-deploy db-protect-sql | as_superuser >/dev/null
  say "PostgreSQL: the audit log belongs to halite_deploy_owner (the control plane can only add entries)"
fi

if [ -n "$admin" ]; then
  as_service user add "$admin" --role admin --config "$config"
fi

if [ -d /run/systemd/system ]; then
  systemctl daemon-reload
  systemctl enable halite-deploy >/dev/null 2>&1
  systemctl enable --now halite-deploy-backup.timer >/dev/null 2>&1
  if [ "$start" = 1 ]; then
    if systemctl is-active --quiet halite-deploy; then systemctl restart halite-deploy; else systemctl start halite-deploy; fi
    say "halite-deploy is running: journalctl -u halite-deploy -f"
  fi
  if [ "$web" = 1 ]; then
    systemctl enable halite-deploy-web >/dev/null 2>&1
    if [ "$start" = 1 ]; then
      if systemctl is-active --quiet halite-deploy-web; then systemctl restart halite-deploy-web; else systemctl start halite-deploy-web; fi
      say "halite-deploy-web is running: journalctl -u halite-deploy-web -f"
    fi
  fi
else
  say "systemd isn't running here: not enabling or starting the service"
fi
port=$(sed -n 's/^listen = "[^"]*:\([0-9]*\)".*/\1/p' "$config" | tail -1)
say ""
say "Remember: open the host port${port:+ ($port)} in the firewall only to your hosts' addresses (IPv4 and IPv6)."
say "Admin commands run as the service user, e.g.:"
say "  sudo -u $user halite-deploy servers add <server> --config $config"
say "Restore a backup as root: sudo halite-deploy restore <backup dir> --config $config"
say "Backups run daily into /var/lib/halite-deploy/backups; copy them off this server too, encrypted"
say "(each holds the CA key and secret.key)."
