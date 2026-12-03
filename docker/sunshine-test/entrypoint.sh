#!/usr/bin/env bash
set -euo pipefail

mkdir -p /config/credentials "${XDG_RUNTIME_DIR:-/tmp/runtime-lizard}"
chmod 700 "${XDG_RUNTIME_DIR:-/tmp/runtime-lizard}"

# Clean any leftover X lock when restarting the container.
rm -f /tmp/.X99-lock /tmp/.X11-unix/X99

Xvfb :99 -screen 0 1280x720x24 -ac +extension RANDR >/tmp/xvfb.log 2>&1 &
for _ in $(seq 1 50); do
  if [ -S /tmp/.X11-unix/X99 ]; then
    break
  fi
  sleep 0.1
done

export DISPLAY=:99
openbox >/tmp/openbox.log 2>&1 &
xclock -digital -update 1 -geometry 320x100+40+40 >/dev/null 2>&1 &
xterm -geometry 80x20+40+170 -e "sh -c 'while true; do date; sleep 1; done'" >/dev/null 2>&1 &

# Provide a dummy PulseAudio sink so Sunshine can capture silent audio frames cleanly.
pulseaudio --daemonize=yes --exit-idle-time=-1 >/dev/null 2>&1 || true
pactl load-module module-null-sink sink_name=dummy >/dev/null 2>&1 || true

if [ ! -f /config/sunshine.conf ]; then
  cp /opt/sunshine-test/sunshine.conf /config/sunshine.conf
fi
if [ ! -f /config/apps.json ]; then
  cp /opt/sunshine-test/apps.json /config/apps.json
fi

if [ ! -e /dev/uinput ]; then
  echo "INFO: /dev/uinput not present; disabling virtual input devices for headless capture testing"
  for key in keyboard mouse controller; do
    if ! grep -q "^${key}[[:space:]]*=" /config/sunshine.conf; then
      echo "${key} = disabled" >> /config/sunshine.conf
    fi
  done
fi

if [ ! -f /config/credentials/cakey.pem ] || [ ! -f /config/credentials/cacert.pem ]; then
  openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout /config/credentials/cakey.pem \
    -out /config/credentials/cacert.pem \
    -days 3650 \
    -subj "/CN=molcajete-sunshine-test" \
    -addext "basicConstraints=CA:FALSE"
  chmod 600 /config/credentials/cakey.pem
fi

if [ ! -f /config/sunshine_state.json ]; then
  /usr/bin/sunshine --creds "${SUNSHINE_USER:-admin}" "${SUNSHINE_PASS:-sunshine123}" /config/sunshine.conf
fi

exec /usr/bin/sunshine /config/sunshine.conf
