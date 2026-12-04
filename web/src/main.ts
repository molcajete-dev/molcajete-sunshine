import {emitLeave, emitOpenMenu, emitReady, emitStatus, listenHostMessages} from './bridge';
import {InputController} from './input';
import type {ClientToServerMessage, InputMessage, ServerToClientMessage, SessionClientConfig} from './protocol';
import {WebCodecsPlayer} from './webcodecs';
import {WebRtcClient} from './webrtc';

const stageEl = document.getElementById('stage') as HTMLElement;
const videoEl = document.getElementById('webrtc-video') as HTMLVideoElement;
const canvasEl = document.getElementById('webcodecs-canvas') as HTMLCanvasElement;
const hudEl = document.getElementById('hud') as HTMLElement;
const hudTransportEl = document.getElementById('hud-transport') as HTMLElement;
const hudResolutionEl = document.getElementById('hud-resolution') as HTMLElement;
const hudReadOnlyEl = document.getElementById('hud-readonly') as HTMLElement;
const btnUnmute = document.getElementById('btn-unmute') as HTMLButtonElement;
const btnPointer = document.getElementById('btn-pointer') as HTMLButtonElement;
const btnFullscreen = document.getElementById('btn-fullscreen') as HTMLButtonElement;
const btnMenu = document.getElementById('btn-menu') as HTMLButtonElement;
const bannerEl = document.getElementById('banner') as HTMLElement;

let ws: WebSocket | null = null;
let rtc: WebRtcClient | null = null;
let wc: WebCodecsPlayer | null = null;
let input: InputController | null = null;
let config: SessionClientConfig | null = null;
let activeSurface: 'webrtc' | 'ws' = 'webrtc';
let hudHideTimer: number | undefined;
let disposed = false;

function showBanner(text: string | null) {
  if (!text) {
    bannerEl.hidden = true;
    bannerEl.textContent = '';
    return;
  }
  bannerEl.textContent = text;
  bannerEl.hidden = false;
}

function setTransportHud(mode: 'connecting' | 'webrtc' | 'ws') {
  hudTransportEl.dataset.mode = mode;
  hudTransportEl.textContent =
    mode === 'webrtc' ? 'WebRTC (UDP)' : mode === 'ws' ? 'WebSocket' : 'Connecting';
}

function clearHudHideTimer() {
  if (hudHideTimer !== undefined) {
    clearTimeout(hudHideTimer);
    hudHideTimer = undefined;
  }
}

function hideHudNow() {
  clearHudHideTimer();
  hudEl.dataset.visible = 'false';
}

function revealHudTemporarily(delayMs = 2200) {
  hudEl.dataset.visible = 'true';
  clearHudHideTimer();
  if (!btnUnmute.hidden) return;
  hudHideTimer = window.setTimeout(() => {
    hudHideTimer = undefined;
    if (btnUnmute.hidden && !hudEl.matches(':hover') && !hudEl.contains(document.activeElement)) {
      hudEl.dataset.visible = 'false';
    }
  }, delayMs);
}

function sendControl(msg: ClientToServerMessage) {
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  ws.send(JSON.stringify(msg));
}

function switchToWebCodecs(cfg: SessionClientConfig) {
  if (disposed) return;
  rtc?.dispose();
  rtc = null;
  activeSurface = 'ws';
  videoEl.hidden = true;
  canvasEl.hidden = false;
  setTransportHud('ws');

  if (!wc) {
    wc = new WebCodecsPlayer({
      canvas: canvasEl,
      codec: cfg.codec,
      audioEnabled: cfg.audio,
      onNeedIdr: () => sendControl({type: 'idr'}),
      onError: message => {
        showBanner(message);
        emitStatus('failed', 'Decoder error', message);
      },
      onFirstFrame: () => {
        emitStatus('connected');
        revealHudTemporarily();
      },
      onAutoplayBlocked: () => {
        btnUnmute.hidden = false;
        clearHudHideTimer();
        hudEl.dataset.visible = 'true';
      },
    });
  }
  emitStatus('connected');
}

function startWebRtc(cfg: SessionClientConfig) {
  if (disposed) return;
  activeSurface = 'webrtc';
  canvasEl.hidden = true;
  videoEl.hidden = false;
  rtc = new WebRtcClient({
    videoEl,
    codec: cfg.codec,
    audioEnabled: cfg.audio,
    iceServers: cfg.iceServers,
    allowFallback: cfg.transport === 'auto',
    onSignalOffer: sdp => sendControl({type: 'offer', sdp}),
    onSignalIce: candidate => sendControl({type: 'ice', candidate}),
    onConnected: () => {
      setTransportHud('webrtc');
      emitStatus('connected');
      sendControl({type: 'idr'});
      revealHudTemporarily();
    },
    onFallback: reason => {
      console.info('Falling back to WebSocket transport:', reason);
      sendControl({type: 'fallback', reason});
      switchToWebCodecs(cfg);
    },
    onError: message => {
      showBanner(message);
      emitStatus('failed', 'Connection failed', message);
    },
    onAutoplayBlocked: () => {
      btnUnmute.hidden = false;
      clearHudHideTimer();
      hudEl.dataset.visible = 'true';
    },
  });
  void rtc.start().catch(err => {
    const reason = err instanceof Error ? err.message : String(err);
    if (cfg.transport === 'auto') {
      sendControl({type: 'fallback', reason});
      switchToWebCodecs(cfg);
    } else {
      showBanner(reason);
      emitStatus('failed', 'WebRTC error', reason);
    }
  });
}

function setupSession(cfg: SessionClientConfig) {
  config = cfg;
  hudResolutionEl.textContent = `${cfg.width}x${cfg.height} @ ${cfg.fps} fps`;
  hudReadOnlyEl.hidden = !cfg.readOnly;
  btnPointer.hidden = cfg.readOnly;

  const sendInput = (reliable: boolean) => (event: InputMessage) => {
    if (activeSurface === 'webrtc' && rtc) {
      const sent = reliable ? rtc.sendReliable(event) : rtc.sendRealtime(event);
      if (sent) return;
    }
    if (reliable || activeSurface === 'ws') {
      sendControl({type: 'input', event});
    }
  };

  input?.dispose();
  input = new InputController({
    stage: stageEl,
    surface: () => (activeSurface === 'webrtc' ? videoEl : canvasEl),
    streamSize: () => ({width: config?.width ?? 0, height: config?.height ?? 0}),
    readOnly: cfg.readOnly,
    mouseMode: cfg.mouseMode,
    gamepadEnabled: cfg.gamepad,
    sink: {
      sendReliable: sendInput(true),
      sendRealtime: sendInput(false),
    },
    onPointerLockChange: locked => {
      btnPointer.dataset.active = locked ? 'true' : 'false';
      btnPointer.textContent = locked ? 'Unlock mouse (Esc)' : 'Lock mouse';
      if (locked) {
        hideHudNow();
      } else {
        revealHudTemporarily(2200);
      }
    },
    onOpenMenu: () => {
      if (document.pointerLockElement === stageEl) {
        document.exitPointerLock?.();
      }
      emitOpenMenu();
    },
    onFirstGesture: () => {
      void wc?.unlockAudio();
      if (!btnUnmute.hidden) {
        rtc?.unmuteAudio();
        btnUnmute.hidden = true;
        revealHudTemporarily(1200);
      }
    },
  });

  if (cfg.webrtcEnabled && cfg.transport !== 'ws') {
    startWebRtc(cfg);
  } else {
    sendControl({type: 'fallback', reason: 'Client requested WebSocket transport'});
    switchToWebCodecs(cfg);
  }
}

function shutdown(reason?: string) {
  if (disposed) return;
  disposed = true;
  input?.dispose();
  input = null;
  rtc?.dispose();
  rtc = null;
  wc?.dispose();
  wc = null;
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.close(1000, reason ?? 'closing');
  }
  ws = null;
}

function boot() {
  const params = new URLSearchParams(window.location.search);
  const sessionToken = params.get('session');
  if (!sessionToken) {
    const msg = 'Missing session token.';
    showBanner(msg);
    emitStatus('failed', 'Invalid session', msg);
    return;
  }

  emitReady();
  emitStatus('connecting', 'Connecting to Sunshine host...');
  setTransportHud('connecting');

  const stopListenHost = listenHostMessages({
    onInit: msg => {
      if (msg.connectionName) {
        document.title = msg.connectionName;
      }
    },
    onDisconnect: () => {
      shutdown('host requested disconnect');
      emitLeave();
    },
  });

  window.addEventListener('beforeunload', () => {
    stopListenHost();
    shutdown('unload');
  });

  btnUnmute.addEventListener('click', () => {
    rtc?.unmuteAudio();
    void wc?.unlockAudio();
    btnUnmute.hidden = true;
    revealHudTemporarily(1200);
    stageEl.focus();
  });

  btnPointer.addEventListener('click', () => {
    if (document.pointerLockElement === stageEl) {
      document.exitPointerLock?.();
    } else {
      input?.requestPointerLock();
    }
    stageEl.focus();
  });

  btnFullscreen.addEventListener('click', () => {
    if (document.fullscreenElement) {
      void document.exitFullscreen().catch(() => {});
    } else {
      void stageEl.requestFullscreen?.().catch(() => {});
    }
    stageEl.focus();
  });

  btnMenu.addEventListener('click', () => {
    if (document.pointerLockElement === stageEl) {
      document.exitPointerLock?.();
    }
    emitOpenMenu();
  });

  hudEl.addEventListener('mouseenter', () => {
    clearHudHideTimer();
    hudEl.dataset.visible = 'true';
  });

  hudEl.addEventListener('mouseleave', () => {
    if (btnUnmute.hidden && document.pointerLockElement !== stageEl) {
      revealHudTemporarily(600);
    }
  });

  window.addEventListener('mousemove', e => {
    if (document.pointerLockElement === stageEl) return;
    const inTopCenterEdge =
      e.clientY <= 4 && e.clientX >= window.innerWidth * 0.3 && e.clientX <= window.innerWidth * 0.7;
    if (inTopCenterEdge) {
      revealHudTemporarily(2200);
    } else if (
      hudEl.dataset.visible === 'true' &&
      btnUnmute.hidden &&
      e.clientY > 72 &&
      !hudEl.matches(':hover') &&
      !hudEl.contains(document.activeElement) &&
      hudHideTimer === undefined
    ) {
      revealHudTemporarily(600);
    }
  });

  const wsUrl = new URL(`../ws?session=${encodeURIComponent(sessionToken)}`, window.location.href);
  wsUrl.protocol = wsUrl.protocol === 'https:' ? 'wss:' : 'ws:';

  ws = new WebSocket(wsUrl);
  ws.binaryType = 'arraybuffer';

  ws.onopen = () => {
    const width = Math.max(640, Math.round(window.innerWidth * (window.devicePixelRatio || 1)));
    const height = Math.max(480, Math.round(window.innerHeight * (window.devicePixelRatio || 1)));
    sendControl({
      type: 'hello',
      width,
      height,
      devicePixelRatio: window.devicePixelRatio || 1,
    });
  };

  ws.onmessage = event => {
    if (event.data instanceof ArrayBuffer) {
      wc?.handleBinaryFrame(event.data);
      return;
    }
    if (typeof event.data !== 'string') return;
    let msg: ServerToClientMessage;
    try {
      msg = JSON.parse(event.data) as ServerToClientMessage;
    } catch {
      return;
    }
    switch (msg.type) {
      case 'ready':
        setupSession(msg.config);
        break;
      case 'status':
        emitStatus(msg.kind, msg.title, msg.detail);
        break;
      case 'answer':
        void rtc?.setAnswer(msg.sdp);
        break;
      case 'ice':
        void rtc?.addIceCandidate(msg.candidate);
        break;
      case 'fallback':
        if (config) {
          config = {...config, codec: msg.codec, width: msg.width, height: msg.height, fps: msg.fps};
          switchToWebCodecs(config);
        }
        break;
      case 'error':
        showBanner(msg.message);
        emitStatus('failed', 'Stream error', msg.message);
        break;
    }
  };

  ws.onclose = event => {
    if (disposed) return;
    const detail = event.reason || `WebSocket closed (${event.code})`;
    emitStatus('disconnected', 'Disconnected', detail);
    shutdown(detail);
  };

  ws.onerror = () => {
    if (disposed) return;
    showBanner('WebSocket signaling error');
    emitStatus('failed', 'Connection error', 'WebSocket signaling error');
  };
}

boot();
