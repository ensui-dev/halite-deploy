#!/bin/sh
# Installs or upgrades halite-host on this server. Run as root from an unpacked release:
#
#   sudo ./install.sh [--user NAME] [--binary PATH] [--no-start]
#
#   --user NAME    the account deploy scripts run as: the one that owns the projects'
#                  checkouts and scripts (e.g. "deploy"). Default: on an upgrade, the
#                  user the installed unit runs as; on a new install, a system user
#                  "halite-host", created if missing.
#   --binary PATH  the host binary to install (default: ./halite-host next to this script)
#   --no-start     install and enable, but don't start or restart the service
#
# Safe to run again: an upgrade replaces the binary and the unit, keeps the existing
# configuration, and restarts the service, which waits for a running deploy to finish.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
user=""
binary="$here/halite-host"
start=1

die() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }
say() { printf '%s\n' "$*"; }

while [ $# -gt 0 ]; do
  case $1 in
    --user) [ $# -ge 2 ] || die "--user needs a name"; user=$2; shift ;;
    --binary) [ $# -ge 2 ] || die "--binary needs a path"; binary=$2; shift ;;
    --no-start) start=0 ;;
    -h|--help) sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) die "unknown option $1 (see --help)" ;;
  esac
  shift
done

[ "$(id -u)" = 0 ] || die "run as root (sudo ./install.sh ...)"
[ -x "$binary" ] || die "no executable host binary at $binary"
version=$("$binary" --version) || die "$binary doesn't run on this machine (wrong architecture?)"

# Servers installed before the rename (D106) run halite-agent: its unit, configuration and
# state move to halite-host's names below.
old=halite-agent
old_unit=/etc/systemd/system/$old.service

# The account deploy scripts run as. On an upgrade without --user, keep the one the
# installed unit already uses (falling back to halite-host would break the scripts).
unit=/etc/systemd/system/halite-host.service
[ -f "$unit" ] || [ ! -f "$old_unit" ] || unit=$old_unit
if [ -z "$user" ] && [ -f "$unit" ]; then
  user=$(sed -n 's/^User=//p' "$unit" | head -n 1)
  [ -n "$user" ] && say "keeping the installed unit's user $user (pass --user to change it)"
fi
if [ -n "$user" ]; then
  id -u "$user" >/dev/null 2>&1 || die "user $user doesn't exist"
else
  user=halite-host
  if ! id -u "$user" >/dev/null 2>&1; then
    useradd --system --no-create-home --home-dir /var/lib/halite-host --shell /usr/sbin/nologin "$user"
    say "created system user $user"
  fi
fi
group=$(id -gn "$user")
if getent group docker >/dev/null 2>&1 && ! id -nG "$user" | tr ' ' '\n' | grep -qx docker; then
  usermod -aG docker "$user"
  say "added $user to the docker group (deploy scripts run docker; note this is root-equivalent)"
fi

# Moving from halite-agent: stop it (waiting for a running deploy to finish), then move its
# configuration and state and point the configuration at the new names. A copy of the old
# configuration is kept as config.toml.before-halite-host.
if [ ! -e /etc/halite-host ] && { [ -d /etc/$old ] || [ -d /var/lib/$old ]; }; then
  if [ -d /run/systemd/system ] && [ -f "$old_unit" ]; then
    say "stopping $old to move it to halite-host (waits for a running deploy to finish)…"
    systemctl stop $old || true
    systemctl disable $old >/dev/null 2>&1 || true
  fi
  [ ! -d /etc/$old ] || mv /etc/$old /etc/halite-host
  if [ -d /var/lib/$old ] && [ ! -e /var/lib/halite-host ]; then
    mv /var/lib/$old /var/lib/halite-host
  fi
  # The key and certificate enrolment wrote (agent.key, agent.pem) take the new names.
  for f in key pem; do
    if [ -f /var/lib/halite-host/agent.$f ] && [ ! -e /var/lib/halite-host/host.$f ]; then
      mv /var/lib/halite-host/agent.$f /var/lib/halite-host/host.$f
    fi
  done
  if [ -f /etc/halite-host/config.toml ]; then
    cp -p /etc/halite-host/config.toml /etc/halite-host/config.toml.before-halite-host
    sed -i -e "s#/etc/$old/#/etc/halite-host/#g" -e "s#/var/lib/$old#/var/lib/halite-host#g" \
      -e 's#/agent\.pem"#/host.pem"#g' -e 's#/agent\.key"#/host.key"#g' \
      -e 's#agents\.halite\.sh#hosts.halite.sh#g' /etc/halite-host/config.toml
  fi
  rm -f "$old_unit"
  say "moved $old's configuration to /etc/halite-host and its state to /var/lib/halite-host"
fi

# The state directory: the host's key and certificate (renewed in place) and job records.
install -d -m 0700 -o "$user" -g "$group" /var/lib/halite-host
chown "$user:$group" /var/lib/halite-host

# The binary, replaced atomically.
install -m 0755 -o root -g root "$binary" /usr/local/bin/halite-host.new
mv -f /usr/local/bin/halite-host.new /usr/local/bin/halite-host
say "installed /usr/local/bin/halite-host ($version)"
# The old command name keeps working for this release (D106), for scripts that call it.
if [ -e /usr/local/bin/$old ] || [ -L /usr/local/bin/$old ]; then
  ln -sfn halite-host /usr/local/bin/$old
  say "/usr/local/bin/$old now runs halite-host (until the next release)"
fi

# Configuration: root-owned, readable by the host's group, never overwritten.
install -d -m 0750 -o root -g "$group" /etc/halite-host
if [ ! -e /etc/halite-host/config.toml ]; then
  install -m 0640 -o root -g "$group" "$here/config.example.toml" /etc/halite-host/config.toml
  say "wrote /etc/halite-host/config.toml from the example: edit it before starting"
else
  say "kept the existing /etc/halite-host/config.toml"
fi
# The host's group must be able to read everything here (config, certificate, key), also
# after switching --user on an upgrade; only root can change it.
chgrp -R "$group" /etc/halite-host
chmod -R g-w,o-rwx /etc/halite-host

# The systemd unit, for this user.
sed "s/@USER@/$user/" "$here/halite-host.service" > /etc/systemd/system/halite-host.service.new
chmod 0644 /etc/systemd/system/halite-host.service.new
mv -f /etc/systemd/system/halite-host.service.new /etc/systemd/system/halite-host.service
say "installed /etc/systemd/system/halite-host.service (User=$user)"

if [ ! -d /run/systemd/system ]; then
  say "systemd isn't running here: not enabling or starting the service"
  exit 0
fi
systemctl daemon-reload
systemctl enable halite-host >/dev/null 2>&1
if /usr/local/bin/halite-host check --config /etc/halite-host/config.toml; then
  if [ "$start" = 1 ]; then
    if systemctl is-active --quiet halite-host; then
      say "restarting halite-host (waits for a running deploy to finish)…"
      systemctl restart halite-host
    else
      systemctl start halite-host
    fi
    say "halite-host is running: journalctl -u halite-host -f"
  fi
else
  say "the configuration isn't usable yet (see above): fix /etc/halite-host/config.toml, then"
  say "  halite-host check --config /etc/halite-host/config.toml && systemctl start halite-host"
fi
