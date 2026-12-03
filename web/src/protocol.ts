import type {PluginStatusKind} from './bridge';

export type IceServerEntry = {
  urls: string[];
  username?: string;
  credential?: string;
};

export type SessionClientConfig = {
  width: number;
  height: number;
  fps: number;
  codec: 'h264' | 'hevc';
  transport: 'auto' | 'webrtc' | 'ws';
  mouseMode: 'relative' | 'absolute';
  gamepad: boolean;
  audio: boolean;
  readOnly: boolean;
  webrtcEnabled: boolean;
  iceServers: IceServerEntry[];
};

export type ClientToServerMessage =
  | {type: 'hello'; width: number; height: number; devicePixelRatio: number}
  | {type: 'offer'; sdp: string}
  | {type: 'ice'; candidate: RTCIceCandidateInit | null}
  | {type: 'fallback'; reason: string}
  | {type: 'idr'}
  | {type: 'input'; event: InputMessage};

export type ServerToClientMessage =
  | {type: 'ready'; config: SessionClientConfig}
  | {type: 'status'; kind: PluginStatusKind; title?: string; detail?: string}
  | {type: 'answer'; sdp: string}
  | {type: 'ice'; candidate: RTCIceCandidateInit | null}
  | {
      type: 'fallback';
      codec: 'h264' | 'hevc';
      width: number;
      height: number;
      fps: number;
      hasAudio: boolean;
    }
  | {type: 'error'; message: string};

export type InputMessage =
  | {k: 'kd' | 'ku'; vk: number; mod: number}
  | {k: 'mr'; dx: number; dy: number}
  | {k: 'ma'; x: number; y: number; w: number; h: number}
  | {k: 'mb'; action: 'd' | 'u'; btn: number}
  | {k: 'ms'; dx: number; dy: number}
  | {k: 'gc'; pad: number}
  | {
      k: 'gs';
      pad: number;
      btns: number;
      lt: number;
      rt: number;
      lx: number;
      ly: number;
      rx: number;
      ry: number;
    }
  | {k: 'gd'; pad: number}
  | {k: 'idr'};

export const MEDIA_FRAME_VIDEO = 0x01;
export const MEDIA_FRAME_AUDIO = 0x02;
export const VIDEO_FLAG_KEYFRAME = 0x01;
export const VIDEO_FLAG_HEVC = 0x02;
