import {mapKeyboardEvent} from './keymap';
import type {InputMessage} from './protocol';

const RELATIVE_SEND_INTERVAL_MS = 8;
// Chrome enforces ~1.25 s cooldown after exiting Pointer Lock before re-locking succeeds.
const POINTER_LOCK_COOLDOWN_MS = 1300;
const POINTER_LOCK_WARP_GUARD_MS = 50;
const POINTER_LOCK_WARP_THRESHOLD = 800;

export type InputSink = {
  sendReliable: (msg: InputMessage) => void;
  sendRealtime: (msg: InputMessage) => void;
};

export type InputControllerOptions = {
  stage: HTMLElement;
  surface: () => HTMLElement;
  streamSize?: () => {width: number; height: number};
  readOnly: boolean;
  mouseMode: 'relative' | 'absolute';
  gamepadEnabled: boolean;
  sink: InputSink;
  onPointerLockChange: (locked: boolean) => void;
  onOpenMenu: () => void;
  onFirstGesture: () => void;
};

export type RectLike = {left: number; top: number; width: number; height: number};
export type AbsoluteMousePoint = {x: number; y: number; w: number; h: number};

/**
 * Maps client pointer coordinates inside an `object-fit: contain` media element
 * to Moonlight absolute coordinates within the intrinsic video bounds.
 */
export function computeContainedMousePosition(
  clientX: number,
  clientY: number,
  container: RectLike,
  mediaWidth: number,
  mediaHeight: number,
): AbsoluteMousePoint | null {
  if (container.width <= 0 || container.height <= 0) return null;

  const mw = mediaWidth > 0 && mediaHeight > 0 ? mediaWidth : container.width;
  const mh = mediaWidth > 0 && mediaHeight > 0 ? mediaHeight : container.height;
  const containerAspect = container.width / container.height;
  const mediaAspect = mw / mh;

  let renderWidth: number;
  let renderHeight: number;
  let offsetX: number;
  let offsetY: number;

  if (containerAspect > mediaAspect) {
    renderHeight = container.height;
    renderWidth = container.height * mediaAspect;
    offsetX = (container.width - renderWidth) / 2;
    offsetY = 0;
  } else {
    renderWidth = container.width;
    renderHeight = container.width / mediaAspect;
    offsetX = 0;
    offsetY = (container.height - renderHeight) / 2;
  }

  const normX = Math.max(0, Math.min(1, (clientX - (container.left + offsetX)) / renderWidth));
  const normY = Math.max(0, Math.min(1, (clientY - (container.top + offsetY)) / renderHeight));
  const refW = Math.min(32767, Math.max(1, Math.round(mw)));
  const refH = Math.min(32767, Math.max(1, Math.round(mh)));

  return {
    x: Math.round(normX * refW),
    y: Math.round(normY * refH),
    w: refW,
    h: refH,
  };
}

/**
 * Extracts i16-clamped integer deltas from fractional accumulated motion while
 * preserving sub-pixel remainders so slow trackpad movement is not lost.
 */
export function extractRelativeDelta(
  accumX: number,
  accumY: number,
): {dx: number; dy: number; remX: number; remY: number} {
  const clampI16 = (v: number) => Math.max(-32768, Math.min(32767, v));
  const rawDx = Math.trunc(accumX);
  const rawDy = Math.trunc(accumY);
  const dx = clampI16(rawDx) || 0;
  const dy = clampI16(rawDy) || 0;
  return {
    dx,
    dy,
    remX: accumX - dx,
    remY: accumY - dy,
  };
}

// Moonlight ControllerButtons bitmask (matches XInput / moonlight-common-c LiInput).
const BTN_UP = 0x0001;
const BTN_DOWN = 0x0002;
const BTN_LEFT = 0x0004;
const BTN_RIGHT = 0x0008;
const BTN_START = 0x0010;
const BTN_BACK = 0x0020;
const BTN_LS = 0x0040;
const BTN_RS = 0x0080;
const BTN_LB = 0x0100;
const BTN_RB = 0x0200;
const BTN_SPECIAL = 0x0400;
const BTN_A = 0x1000;
const BTN_B = 0x2000;
const BTN_X = 0x4000;
const BTN_Y = 0x8000;

function mapDomMouseButton(button: number): number | null {
  switch (button) {
    case 0:
      return 1; // Left
    case 1:
      return 2; // Middle
    case 2:
      return 3; // Right
    case 3:
      return 4; // X1
    case 4:
      return 5; // X2
    default:
      return null;
  }
}

export class InputController {
  private readonly opts: InputControllerOptions;
  private readonly pressedKeys = new Map<string, {vk: number; mod: number}>();
  private readonly pressedButtons = new Set<number>();
  private readonly connectedPads = new Set<number>();
  private rafId: number | null = null;
  private disposed = false;
  private pointerLockUnsupported = false;
  private wasPointerLocked = false;
  private lastPointerLockExitAt = -Infinity;
  private lastPointerLockEnterAt = -Infinity;
  private pendingRelX = 0;
  private pendingRelY = 0;
  private lastRelSendAt = 0;
  private relFlushTimer: number | null = null;

  constructor(opts: InputControllerOptions) {
    this.opts = opts;
    this.attach();
  }

  requestPointerLock() {
    if (this.opts.readOnly) return;
    if (document.pointerLockElement === this.opts.stage) return;
    if (typeof this.opts.stage.requestPointerLock !== 'function') {
      this.pointerLockUnsupported = true;
      return;
    }
    void Promise.resolve(this.opts.stage.requestPointerLock()).catch(err => {
      // Only treat NotSupportedError as permanent; cooldown SecurityError is transient.
      if (err instanceof DOMException && err.name === 'NotSupportedError') {
        this.pointerLockUnsupported = true;
      }
    });
  }

  releaseAllKeys() {
    for (const {vk, mod} of this.pressedKeys.values()) {
      this.opts.sink.sendReliable({k: 'ku', vk, mod});
    }
    this.pressedKeys.clear();
  }

  releaseAllMouseButtons() {
    for (const btn of this.pressedButtons) {
      this.opts.sink.sendReliable({k: 'mb', action: 'u', btn});
    }
    this.pressedButtons.clear();
  }

  dispose() {
    this.disposed = true;
    this.resetRelativeMotion();
    this.releaseAllKeys();
    this.releaseAllMouseButtons();
    for (const pad of this.connectedPads) {
      this.opts.sink.sendReliable({k: 'gd', pad});
    }
    this.connectedPads.clear();
    if (this.rafId !== null) {
      cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
    this.detach();
  }

  private readonly onKeyDown = (e: KeyboardEvent) => {
    this.opts.onFirstGesture();
    if (e.ctrlKey && e.altKey && e.shiftKey && e.code === 'KeyM') {
      e.preventDefault();
      this.opts.onOpenMenu();
      return;
    }
    if (this.opts.readOnly) return;

    const mapped = mapKeyboardEvent(e);
    if (!mapped) return;
    e.preventDefault();
    if (e.repeat) return;

    this.pressedKeys.set(e.code, mapped);
    this.opts.sink.sendReliable({k: 'kd', vk: mapped.vk, mod: mapped.mod});
  };

  private readonly onKeyUp = (e: KeyboardEvent) => {
    if (this.opts.readOnly) return;
    const mapped = mapKeyboardEvent(e) ?? this.pressedKeys.get(e.code) ?? null;
    if (!mapped) return;
    e.preventDefault();
    this.pressedKeys.delete(e.code);
    this.opts.sink.sendReliable({k: 'ku', vk: mapped.vk, mod: mapped.mod});
  };

  private readonly onBlur = () => {
    this.resetRelativeMotion();
    this.releaseAllKeys();
    this.releaseAllMouseButtons();
  };

  private clearRelativeFlushTimer() {
    if (this.relFlushTimer !== null) {
      clearTimeout(this.relFlushTimer);
      this.relFlushTimer = null;
    }
  }

  private resetRelativeMotion() {
    this.clearRelativeFlushTimer();
    this.pendingRelX = 0;
    this.pendingRelY = 0;
  }

  private flushRelativeMouse() {
    this.clearRelativeFlushTimer();
    const {dx, dy, remX, remY} = extractRelativeDelta(this.pendingRelX, this.pendingRelY);
    if (dx === 0 && dy === 0) return;
    this.pendingRelX = remX;
    this.pendingRelY = remY;
    this.lastRelSendAt = performance.now();
    // Send over the reliable ordered channel so deltas cannot drop or overtake clicks.
    this.opts.sink.sendReliable({k: 'mr', dx, dy});
  }

  private resolveAbsoluteMouse(e: MouseEvent): AbsoluteMousePoint | null {
    const el = this.opts.surface();
    const rect = el.getBoundingClientRect();
    let mw = 0;
    let mh = 0;
    if (el instanceof HTMLVideoElement && el.videoWidth > 0 && el.videoHeight > 0) {
      mw = el.videoWidth;
      mh = el.videoHeight;
    } else if (el instanceof HTMLCanvasElement && el.width > 0 && el.height > 0) {
      mw = el.width;
      mh = el.height;
    } else {
      const size = this.opts.streamSize?.();
      if (size && size.width > 0 && size.height > 0) {
        mw = size.width;
        mh = size.height;
      }
    }
    return computeContainedMousePosition(e.clientX, e.clientY, rect, mw, mh);
  }

  private readonly onMouseMove = (e: MouseEvent) => {
    if (this.opts.readOnly) return;
    if (document.pointerLockElement === this.opts.stage) {
      if (!Number.isFinite(e.movementX) || !Number.isFinite(e.movementY)) return;
      const now = performance.now();
      if (
        now - this.lastPointerLockEnterAt < POINTER_LOCK_WARP_GUARD_MS &&
        (Math.abs(e.movementX) > POINTER_LOCK_WARP_THRESHOLD ||
          Math.abs(e.movementY) > POINTER_LOCK_WARP_THRESHOLD)
      ) {
        return;
      }

      this.pendingRelX += e.movementX;
      this.pendingRelY += e.movementY;
      if (Math.trunc(this.pendingRelX) === 0 && Math.trunc(this.pendingRelY) === 0) return;

      const elapsed = now - this.lastRelSendAt;
      if (elapsed >= RELATIVE_SEND_INTERVAL_MS) {
        this.flushRelativeMouse();
      } else if (this.relFlushTimer === null) {
        this.relFlushTimer = window.setTimeout(
          () => this.flushRelativeMouse(),
          Math.max(1, RELATIVE_SEND_INTERVAL_MS - elapsed),
        );
      }
      return;
    }

    if (!(e.target instanceof Node) || !this.opts.stage.contains(e.target)) return;
    const pos = this.resolveAbsoluteMouse(e);
    if (!pos) return;
    this.opts.sink.sendRealtime({k: 'ma', ...pos});
  };

  private readonly onMouseDown = (e: MouseEvent) => {
    this.opts.onFirstGesture();
    const locked = document.pointerLockElement === this.opts.stage;
    if (!locked) {
      if (!(e.target instanceof Node) || !this.opts.stage.contains(e.target)) return;
      if ((e.target as HTMLElement | null)?.closest('.hud')) return;
    }
    if (document.activeElement !== this.opts.stage) {
      this.opts.stage.focus();
    }
    if (this.opts.readOnly) return;

    const inCooldown = performance.now() - this.lastPointerLockExitAt < POINTER_LOCK_COOLDOWN_MS;
    if (
      this.opts.mouseMode === 'relative' &&
      !this.pointerLockUnsupported &&
      !inCooldown &&
      typeof this.opts.stage.requestPointerLock === 'function' &&
      !locked
    ) {
      e.preventDefault();
      this.requestPointerLock();
      return;
    }

    const btn = mapDomMouseButton(e.button);
    if (btn === null) return;
    e.preventDefault();
    if (locked) {
      this.flushRelativeMouse();
    } else {
      const pos = this.resolveAbsoluteMouse(e);
      if (pos) {
        this.opts.sink.sendReliable({k: 'ma', ...pos});
      }
    }
    this.pressedButtons.add(btn);
    this.opts.sink.sendReliable({k: 'mb', action: 'd', btn});
  };

  private readonly onMouseUp = (e: MouseEvent) => {
    if ((e.target as HTMLElement | null)?.closest('.hud')) return;
    if (this.opts.readOnly) return;
    const btn = mapDomMouseButton(e.button);
    if (btn === null) return;
    e.preventDefault();
    if (document.pointerLockElement === this.opts.stage) {
      this.flushRelativeMouse();
    }
    if (this.pressedButtons.delete(btn)) {
      this.opts.sink.sendReliable({k: 'mb', action: 'u', btn});
    }
  };

  private readonly onWheel = (e: WheelEvent) => {
    if (this.opts.readOnly) return;
    e.preventDefault();
    if (document.pointerLockElement === this.opts.stage) {
      this.flushRelativeMouse();
    }
    // Standard Moonlight scroll unit is +-120 per detent; invert DOM deltaY.
    const dy = e.deltaY !== 0 ? Math.round(-Math.sign(e.deltaY) * Math.min(240, Math.max(30, Math.abs(e.deltaY)))) : 0;
    const dx = e.deltaX !== 0 ? Math.round(Math.sign(e.deltaX) * Math.min(240, Math.max(30, Math.abs(e.deltaX)))) : 0;
    if (dx !== 0 || dy !== 0) {
      this.opts.sink.sendRealtime({k: 'ms', dx, dy});
    }
  };

  private readonly onContextMenu = (e: MouseEvent) => {
    e.preventDefault();
  };

  private readonly onPointerLockChange = () => {
    const locked = document.pointerLockElement === this.opts.stage;
    this.resetRelativeMotion();
    if (locked) {
      this.pointerLockUnsupported = false;
      this.lastPointerLockEnterAt = performance.now();
    } else {
      if (this.wasPointerLocked) {
        this.lastPointerLockExitAt = performance.now();
      }
      this.releaseAllMouseButtons();
      this.releaseAllKeys();
    }
    this.wasPointerLocked = locked;
    this.opts.onPointerLockChange(locked);
  };

  private readonly onPointerLockError = () => {
    this.resetRelativeMotion();
  };

  private readonly onGamepadConnected = (e: GamepadEvent) => {
    if (!this.opts.gamepadEnabled || this.opts.readOnly) return;
    const pad = e.gamepad.index;
    if (pad >= 0 && pad < 16 && !this.connectedPads.has(pad)) {
      this.connectedPads.add(pad);
      this.opts.sink.sendReliable({k: 'gc', pad});
    }
  };

  private readonly onGamepadDisconnected = (e: GamepadEvent) => {
    const pad = e.gamepad.index;
    if (this.connectedPads.delete(pad)) {
      this.opts.sink.sendReliable({k: 'gd', pad});
    }
  };

  private readonly pollGamepads = () => {
    if (this.disposed) return;
    if (this.opts.gamepadEnabled && !this.opts.readOnly && navigator.getGamepads) {
      const pads = navigator.getGamepads();
      for (const gp of pads) {
        if (!gp || gp.index < 0 || gp.index >= 16) continue;
        if (!this.connectedPads.has(gp.index)) {
          this.connectedPads.add(gp.index);
          this.opts.sink.sendReliable({k: 'gc', pad: gp.index});
        }
        const pressed = (idx: number) => Boolean(gp.buttons[idx]?.pressed);
        let btns = 0;
        if (pressed(0)) btns |= BTN_A;
        if (pressed(1)) btns |= BTN_B;
        if (pressed(2)) btns |= BTN_X;
        if (pressed(3)) btns |= BTN_Y;
        if (pressed(4)) btns |= BTN_LB;
        if (pressed(5)) btns |= BTN_RB;
        if (pressed(8)) btns |= BTN_BACK;
        if (pressed(9)) btns |= BTN_START;
        if (pressed(10)) btns |= BTN_LS;
        if (pressed(11)) btns |= BTN_RS;
        if (pressed(12)) btns |= BTN_UP;
        if (pressed(13)) btns |= BTN_DOWN;
        if (pressed(14)) btns |= BTN_LEFT;
        if (pressed(15)) btns |= BTN_RIGHT;
        if (pressed(16)) btns |= BTN_SPECIAL;

        const deadzone = (v: number) => (Math.abs(v) < 0.05 ? 0 : Math.max(-1, Math.min(1, v)));
        this.opts.sink.sendRealtime({
          k: 'gs',
          pad: gp.index,
          btns,
          lt: gp.buttons[6]?.value ?? 0,
          rt: gp.buttons[7]?.value ?? 0,
          lx: deadzone(gp.axes[0] ?? 0),
          // Standard Gamepad API Y-axis down is +1; Moonlight/XInput Y-axis up is +1.
          ly: deadzone(-(gp.axes[1] ?? 0)),
          rx: deadzone(gp.axes[2] ?? 0),
          ry: deadzone(-(gp.axes[3] ?? 0)),
        });
      }
    }
    this.rafId = requestAnimationFrame(this.pollGamepads);
  };

  private attach() {
    window.addEventListener('keydown', this.onKeyDown);
    window.addEventListener('keyup', this.onKeyUp);
    window.addEventListener('blur', this.onBlur);
    document.addEventListener('pointerlockchange', this.onPointerLockChange);
    document.addEventListener('pointerlockerror', this.onPointerLockError);
    document.addEventListener('mousemove', this.onMouseMove);
    document.addEventListener('mousedown', this.onMouseDown);
    window.addEventListener('mouseup', this.onMouseUp);
    this.opts.stage.addEventListener('wheel', this.onWheel, {passive: false});
    this.opts.stage.addEventListener('contextmenu', this.onContextMenu);
    window.addEventListener('gamepadconnected', this.onGamepadConnected);
    window.addEventListener('gamepaddisconnected', this.onGamepadDisconnected);
    if (this.opts.gamepadEnabled) {
      this.rafId = requestAnimationFrame(this.pollGamepads);
    }
  }

  private detach() {
    window.removeEventListener('keydown', this.onKeyDown);
    window.removeEventListener('keyup', this.onKeyUp);
    window.removeEventListener('blur', this.onBlur);
    document.removeEventListener('pointerlockchange', this.onPointerLockChange);
    document.removeEventListener('pointerlockerror', this.onPointerLockError);
    document.removeEventListener('mousemove', this.onMouseMove);
    document.removeEventListener('mousedown', this.onMouseDown);
    window.removeEventListener('mouseup', this.onMouseUp);
    this.opts.stage.removeEventListener('wheel', this.onWheel);
    this.opts.stage.removeEventListener('contextmenu', this.onContextMenu);
    window.removeEventListener('gamepadconnected', this.onGamepadConnected);
    window.removeEventListener('gamepaddisconnected', this.onGamepadDisconnected);
  }
}
