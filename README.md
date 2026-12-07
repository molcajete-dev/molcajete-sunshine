# molcajete-sunshine

External protocol plugin (`apiVersion: 1`) that adds [Sunshine](https://app.lizardbyte.dev/Sunshine/) / [Apollo](https://github.com/ClassicOldSong/Apollo) / Moonlight remote streaming support to [molcajete](https://github.com/molcajete-dev/molcajete).

Because the underlying Moonlight client protocol implementation (`moonlight-common-rust`) is licensed under `GPL-3.0-or-later`, `molcajete-sunshine` runs as a separate out-of-process HTTP + WebSocket + WebRTC plugin rather than being linked into `molcajete`.

## Architecture

```text
Browser (molcajete React UI)
  ├── /api/*                      ──▶ molcajete-gateway (auth, RBAC, AES-256-GCM secrets, audit, history)
  └── <iframe src="/plugins/sunshine/client/index.html?session=...">
        ├── Assets & Signaling WS ──▶ molcajete-gateway (/plugins/sunshine/* proxy)
        │                                └──▶ molcajete-sunshine (:4830)
        └── WebRTC Media & Input  ◀── UDP Mux (:4831/udp) ──▶ molcajete-sunshine ──▶ Sunshine / Apollo Host
```

- **WebRTC first, WebSocket fallback**: Video (H.264 / HEVC passthrough) and audio (Opus) stream over WebRTC using per-interface ephemeral UDP sockets by default (or a single multiplexed `UDPMux` port on the primary IPv4 interface when `--webrtc-udp-port` is set). Input uses two DataChannels (`input-reliable` for keyboard/clicks/control, `input-realtime` unordered/unreliable for mouse deltas and gamepad axes). When UDP is blocked or `transport = "ws"` is selected, media and input fall back automatically over the proxied WebSocket using browser WebCodecs (`VideoDecoder` + `AudioDecoder`).
- **Gateway-managed secrets**: RSA client certificate/key and server certificate generated during Sunshine PIN pairing are returned to `molcajete-gateway` via `setParameters` and stored encrypted with AES-256-GCM.
- **Single self-contained binary**: Built frontend assets from `web/dist/` are embedded into the Rust binary via `rust-embed`.

## Gateway Configuration

Configure the plugin in `molcajete-gateway` (see the [External Protocol Plugins guide](https://github.com/molcajete-dev/molcajete/blob/main/docs/plugins.md)). Add the plugin to `gateway.toml`:

```toml
[[plugins]]
id = "sunshine"
url = "http://127.0.0.1:4830"
shared_secret_file = "/etc/molcajete/sunshine.key"
timeout_secs = 10
```

Or via CLI / environment variable:

```sh
MOLCAJETE_PLUGINS=sunshine=http://127.0.0.1:4830
MOLCAJETE_PLUGIN_SUNSHINE_SHARED_SECRET_FILE=/etc/molcajete/sunshine.key
```

The shared secret is required on both sides: the gateway does not start with a plugin that has none, and `molcajete-sunshine` does not start without `--shared-secret-file` or `--shared-secret`.

## Prebuilt Releases

Prebuilt multi-arch container images (`linux/amd64`, `linux/arm64`) and native binary archives (Linux, macOS, Windows) are published for each release tag:

- **Docker (GHCR)**:

  ```sh
  docker run -d --name molcajete-sunshine \
    -p 4830:4830 \
    -e MOLCAJETE_SUNSHINE_SHARED_SECRET_FILE=/etc/molcajete/sunshine.key \
    -v /etc/molcajete/sunshine.key:/etc/molcajete/sunshine.key:ro \
    ghcr.io/molcajete-dev/molcajete-sunshine:latest
  ```

- **Native archives**: Download `molcajete-sunshine-<tag>-<target>.{tar.gz,zip}` and verify checksums against `SHA256SUMS.txt` on the [Releases page](https://github.com/molcajete-dev/molcajete-sunshine/releases). Linux archives include `systemd/molcajete-sunshine.service`, and Windows archives include `run-sunshine.ps1`.
- **Homebrew / Scoop** (stable releases):

  ```sh
  brew install molcajete-dev/tap/molcajete-sunshine
  brew services start molcajete-sunshine
  ```

  ```powershell
  # Windows (Scoop):
  scoop bucket add molcajete https://github.com/molcajete-dev/scoop-bucket
  scoop install molcajete-sunshine
  ```

## Running

```sh
# 1. Build embedded web player
(cd web && bun install && bun run build)

# 2. Run plugin server (omit --webrtc-udp-port for ephemeral UDP, or pass e.g. 4831 to mux on one port)
cargo run -- \
  --listen 0.0.0.0:4830 \
  --shared-secret-file /etc/molcajete/sunshine.key
```

### Options

| Flag / Env | Default | Description |
| --- | --- | --- |
| `--listen` / `MOLCAJETE_SUNSHINE_LISTEN` | `0.0.0.0:4830` | HTTP/WebSocket bind address for manifest, `/internal/*`, `/ws`, and `/client/*` |
| `--shared-secret` / `MOLCAJETE_SUNSHINE_SHARED_SECRET` | required (or the file) | Bearer token required on `/manifest.json` and `/internal/*` |
| `--shared-secret-file` / `MOLCAJETE_SUNSHINE_SHARED_SECRET_FILE` | required (or the secret) | Path to file containing the shared bearer token |
| `--webrtc-udp-port` / `MOLCAJETE_SUNSHINE_WEBRTC_UDP_PORT` | unset (ephemeral) | WebRTC UDP mode: unset uses ephemeral per-interface UDP sockets; `0` disables WebRTC and forces WS; `1..=65535` binds a single multiplexed UDP port on the primary IPv4 interface |
| `--webrtc-public-ip` / `MOLCAJETE_SUNSHINE_WEBRTC_PUBLIC_IP` | none | Optional 1:1 NAT public IP advertised as WebRTC host candidate |
| `--stun-server` / `MOLCAJETE_SUNSHINE_STUN_SERVER` | `stun:stun.l.google.com:19302` | STUN URL sent to browser & used when NAT mapping is absent (empty disables) |
| `--turn-server` / `MOLCAJETE_SUNSHINE_TURN_SERVER` | none | Optional TURN server URL |
| `--turn-username` / `MOLCAJETE_SUNSHINE_TURN_USERNAME` | none | Optional TURN username |
| `--turn-password` / `MOLCAJETE_SUNSHINE_TURN_PASSWORD` | none | Optional TURN credential |
| `--log-level` / `MOLCAJETE_SUNSHINE_LOG_LEVEL` | `info` | `tracing` env filter |

## Development Checks

```sh
(cd web && bun install && bun run typecheck && bun run build)
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Local Testing with Containerized Sunshine

If you do not have a physical Sunshine host available, [docker/compose.yml](docker/compose.yml) runs a headless `lizardbyte/sunshine` instance (`Xvfb` + `openbox` + live clock/terminal window + `software` x264 encoder) bound to `127.0.0.1`:

```sh
docker compose -f docker/compose.yml up -d --build
```

- Sunshine Web UI: `https://127.0.0.1:47990` (default credentials: `admin` / `sunshine123`)
- Sunshine GameStream HTTP port: `127.0.0.1:47989`
- When `/dev/uinput` is absent inside the container runtime (for example default WSL2 kernels), virtual keyboard/mouse/controller injection is disabled automatically while PIN pairing, app discovery, and live H.264/Opus streaming work normally.

## License

Licensed under the GNU General Public License v3.0 or later ([LICENSE](LICENSE)).
