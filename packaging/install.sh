#!/bin/sh
# Installs or upgrades halite-agent on this server. Run as root from an unpacked release:
#
#   sudo ./install.sh [--user NAME] [--binary PATH] [--no-start]
#
#   --user NAME    the account deploy scripts run as: the one that owns the projects'
#                  checkouts and scripts (e.g. "deploy"). Default: on an upgrade, the
#                  user the installed unit runs as; on a new install, a system user
#                  "halite-agent", created if missing.
#   --binary PATH  the agent binary to install (default: ./halite-agent next to this script)
#   --no-start     install and enable, but don't start or restart the service
#
# Safe to run again: an upgrade replaces the binary and the unit, keeps the existing
# configuration, and restarts the service, which waits for a running deploy to finish.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
user=""
binary="$here/halite-agent"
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
[ -x "$binary" ] || die "no executable agent binary at $binary"
version=$("$binary" --version) || die "$binary doesn't run on this machine (wrong architecture?)"

# The account deploy scripts run as. On an upgrade without --user, keep the one the
# installed unit already uses (falling back to halite-agent would break the scripts).
unit=/etc/systemd/system/halite-agent.service
if [ -z "$user" ] && [ -f "$unit" ]; then
  user=$(sed -n 's/^User=//p' "$unit" | head -n 1)
  [ -n "$user" ] && say "keeping the installed unit's user $user (pass --user to change it)"
fi
if [ -n "$user" ]; then
  id -u "$user" >/dev/null 2>&1 || die "user $user doesn't exist"
else
  user=halite-agent
  if ! id -u "$user" >/dev/null 2>&1; then
    useradd --system --no-create-home --home-dir /var/lib/halite-agent --shell /usr/sbin/nologin "$user"
    say "created system user $user"
  fi
fi
group=$(id -gn "$user")
if getent group docker >/dev/null 2>&1 && ! id -nG "$user" | tr ' ' '\n' | grep -qx docker; then
  usermod -aG docker "$user"
  say "added $user to the docker group (deploy scripts run docker; note this is root-equivalent)"
fi

# The state directory: the agent's key and certificate (renewed in place) and job records.
install -d -m 0700 -o "$user" -g "$group" /var/lib/halite-agent
chown "$user:$group" /var/lib/halite-agent

# The binary, replaced atomically.
install -m 0755 -o root -g root "$binary" /usr/local/bin/halite-agent.new
mv -f /usr/local/bin/halite-agent.new /usr/local/bin/halite-agent
say "installed /usr/local/bin/halite-agent ($version)"

# Configuration: root-owned, readable by the agent's group, never overwritten.
install -d -m 0750 -o root -g "$group" /etc/halite-agent
if [ ! -e /etc/halite-agent/config.toml ]; then
  install -m 0640 -o root -g "$group" "$here/config.example.toml" /etc/halite-agent/config.toml
  say "wrote /etc/halite-agent/config.toml from the example: edit it before starting"
else
  say "kept the existing /etc/halite-agent/config.toml"
fi
# The agent's group must be able to read everything here (config, certificate, key), also
# after switching --user on an upgrade; only root can change it.
chgrp -R "$group" /etc/halite-agent
chmod -R g-w,o-rwx /etc/halite-agent

# The systemd unit, for this user.
sed "s/@USER@/$user/" "$here/halite-agent.service" > /etc/systemd/system/halite-agent.service.new
chmod 0644 /etc/systemd/system/halite-agent.service.new
mv -f /etc/systemd/system/halite-agent.service.new /etc/systemd/system/halite-agent.service
say "installed /etc/systemd/system/halite-agent.service (User=$user)"

if [ ! -d /run/systemd/system ]; then
  say "systemd isn't running here: not enabling or starting the service"
  exit 0
fi
systemctl daemon-reload
systemctl enable halite-agent >/dev/null 2>&1
if /usr/local/bin/halite-agent check --config /etc/halite-agent/config.toml; then
  if [ "$start" = 1 ]; then
    if systemctl is-active --quiet halite-agent; then
      say "restarting halite-agent (waits for a running deploy to finish)…"
      systemctl restart halite-agent
    else
      systemctl start halite-agent
    fi
    say "halite-agent is running: journalctl -u halite-agent -f"
  fi
else
  say "the configuration isn't usable yet (see above): fix /etc/halite-agent/config.toml, then"
  say "  halite-agent check --config /etc/halite-agent/config.toml && systemctl start halite-agent"
fi
