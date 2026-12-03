import {mapKeyboardEvent} from './keymap';
import type {InputMessage} from './protocol';

export type InputSink = {
  sendReliable: (msg: InputMessage) => void;
  sendRealtime: (msg: InputMessage) => void;
};

export type InputControllerOptions = {
  stage: HTMLElement;
  surface: () => HTMLElement;
  readOnly: boolean;
  mouseMode: 'relative' | 'absolute';
  gamepadEnabled: boolean;
  sink: InputSink;
  onPointerLockChange: (locked: boolean) => void;
  onOpenMenu: () => void;
  onFirstGesture: () => void;
};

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
  private readonly connectedPads = new Set<number>();
  private rafId: number | null = null;
  private disposed = false;

  constructor(opts: InputControllerOptions) {
    this.opts = opts;
    this.attach();
  }

  requestPointerLock() {
    if (this.opts.readOnly) return;
    if (document.pointerLockElement === this.opts.stage) return;
    void Promise.resolve(this.opts.stage.requestPointerLock?.()).catch(() => {
      // Browsers reject Pointer Lock if triggered without a direct user gesture.
    });
  }

  releaseAllKeys() {
    for (const {vk, mod} of this.pressedKeys.values()) {
      this.opts.sink.sendReliable({k: 'ku', vk, mod});
    }
    this.pressedKeys.clear();
  }

  dispose() {
    this.disposed = true;
    this.releaseAllKeys();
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
    this.releaseAllKeys();
  };

  private readonly onMouseMove = (e: MouseEvent) => {
    if (this.opts.readOnly) return;
    if (document.pointerLockElement === this.opts.stage) {
      if (e.movementX !== 0 || e.movementY !== 0) {
        this.opts.sink.sendRealtime({k: 'mr', dx: Math.round(e.movementX), dy: Math.round(e.movementY)});
      }
      return;
    }

    const rect = this.opts.surface().getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    const x = Math.max(0, Math.min(rect.width, e.clientX - rect.left));
    const y = Math.max(0, Math.min(rect.height, e.clientY - rect.top));
    this.opts.sink.sendRealtime({
      k: 'ma',
      x: Math.round(x),
      y: Math.round(y),
      w: Math.round(rect.width),
      h: Math.round(rect.height),
    });
  };

  private readonly onMouseDown = (e: MouseEvent) => {
    this.opts.onFirstGesture();
    if ((e.target as HTMLElement | null)?.closest('.hud')) return;
    this.opts.stage.focus();
    if (this.opts.readOnly) return;

    if (this.opts.mouseMode === 'relative' && document.pointerLockElement !== this.opts.stage) {
      this.requestPointerLock();
    }

    const btn = mapDomMouseButton(e.button);
    if (btn === null) return;
    e.preventDefault();
    this.opts.sink.sendReliable({k: 'mb', action: 'd', btn});
  };

  private readonly onMouseUp = (e: MouseEvent) => {
    if ((e.target as HTMLElement | null)?.closest('.hud')) return;
    if (this.opts.readOnly) return;
    const btn = mapDomMouseButton(e.button);
    if (btn === null) return;
    e.preventDefault();
    this.opts.sink.sendReliable({k: 'mb', action: 'u', btn});
  };

  private readonly onWheel = (e: WheelEvent) => {
    if (this.opts.readOnly) return;
    e.preventDefault();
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
    this.opts.onPointerLockChange(locked);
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
    this.opts.stage.addEventListener('mousemove', this.onMouseMove);
    this.opts.stage.addEventListener('mousedown', this.onMouseDown);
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
    this.opts.stage.removeEventListener('mousemove', this.onMouseMove);
    this.opts.stage.removeEventListener('mousedown', this.onMouseDown);
    window.removeEventListener('mouseup', this.onMouseUp);
    this.opts.stage.removeEventListener('wheel', this.onWheel);
    this.opts.stage.removeEventListener('contextmenu', this.onContextMenu);
    window.removeEventListener('gamepadconnected', this.onGamepadConnected);
    window.removeEventListener('gamepaddisconnected', this.onGamepadDisconnected);
  }
}
