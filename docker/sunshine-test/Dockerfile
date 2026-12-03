FROM lizardbyte/sunshine:latest-ubuntu-24.04

USER root

RUN apt-get update && apt-get install -y --no-install-recommends \
    xvfb \
    openbox \
    x11-apps \
    xterm \
    pulseaudio \
    pulseaudio-utils \
    curl \
    openssl \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY sunshine.conf /opt/sunshine-test/sunshine.conf
COPY apps.json /opt/sunshine-test/apps.json
COPY entrypoint.sh /usr/local/bin/entrypoint.sh

RUN chmod +x /usr/local/bin/entrypoint.sh \
    && mkdir -p /config/credentials \
    && chown -R lizard:lizard /home/lizard/.config /opt/sunshine-test

USER lizard
ENV DISPLAY=:99 \
    HOME=/home/lizard \
    XDG_RUNTIME_DIR=/tmp/runtime-lizard

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
