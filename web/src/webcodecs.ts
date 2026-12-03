import {MEDIA_FRAME_AUDIO, MEDIA_FRAME_VIDEO, VIDEO_FLAG_HEVC, VIDEO_FLAG_KEYFRAME} from './protocol';

export type WebCodecsPlayerOptions = {
  canvas: HTMLCanvasElement;
  codec: 'h264' | 'hevc';
  audioEnabled: boolean;
  onNeedIdr: () => void;
  onError: (message: string) => void;
  onFirstFrame?: () => void;
  onAutoplayBlocked: () => void;
};

export class WebCodecsPlayer {
  private readonly opts: WebCodecsPlayerOptions;
  private readonly ctx: CanvasRenderingContext2D | null;
  private videoDecoder: VideoDecoder | null = null;
  private audioDecoder: AudioDecoder | null = null;
  private audioCtx: AudioContext | null = null;
  private nextAudioTime = 0;
  private awaitingKeyframe = true;
  private lastIdrRequestAt = 0;
  private firstFrameEmitted = false;
  private activeCodec: 'h264' | 'hevc';
  private disposed = false;

  constructor(opts: WebCodecsPlayerOptions) {
    this.opts = opts;
    this.activeCodec = opts.codec;
    this.ctx = opts.canvas.getContext('2d', {alpha: false, desynchronized: true});
    this.initVideo(opts.codec);
    if (opts.audioEnabled) {
      this.initAudio();
    }
  }

  handleBinaryFrame(data: ArrayBuffer) {
    if (this.disposed || data.byteLength < 9) return;
    const view = new DataView(data);
    const kind = view.getUint8(0);
    if (kind === MEDIA_FRAME_VIDEO) {
      if (data.byteLength < 10) return;
      const flags = view.getUint8(1);
      const isKeyframe = (flags & VIDEO_FLAG_KEYFRAME) !== 0;
      const isHevc = (flags & VIDEO_FLAG_HEVC) !== 0;
      const desiredCodec: 'h264' | 'hevc' = isHevc ? 'hevc' : 'h264';
      if (desiredCodec !== this.activeCodec) {
        this.activeCodec = desiredCodec;
        this.awaitingKeyframe = true;
        this.initVideo(desiredCodec);
      }

      if (this.awaitingKeyframe && !isKeyframe) {
        this.requestIdrThrottled();
        return;
      }
      if (isKeyframe) {
        this.awaitingKeyframe = false;
      }

      const timestamp = Number(view.getBigUint64(2));
      const payload = new Uint8Array(data, 10);
      if (!this.videoDecoder || this.videoDecoder.state !== 'configured') return;
      try {
        this.videoDecoder.decode(
          new EncodedVideoChunk({
            type: isKeyframe ? 'key' : 'delta',
            timestamp,
            data: payload,
          }),
        );
      } catch {
        this.awaitingKeyframe = true;
        this.requestIdrThrottled();
      }
    } else if (kind === MEDIA_FRAME_AUDIO && this.opts.audioEnabled) {
      if (!this.audioDecoder || this.audioDecoder.state !== 'configured') return;
      const timestamp = Number(view.getBigUint64(1));
      const payload = new Uint8Array(data, 9);
      try {
        this.audioDecoder.decode(
          new EncodedAudioChunk({
            type: 'key',
            timestamp,
            data: payload,
          }),
        );
      } catch {
        // Ignore transient Opus decode errors.
      }
    }
  }

  async unlockAudio() {
    if (!this.audioCtx) return;
    if (this.audioCtx.state === 'suspended') {
      await this.audioCtx.resume();
    }
  }

  dispose() {
    this.disposed = true;
    try {
      this.videoDecoder?.close();
    } catch {
      // Ignore close error.
    }
    try {
      this.audioDecoder?.close();
    } catch {
      // Ignore close error.
    }
    if (this.audioCtx) {
      void this.audioCtx.close().catch(() => {});
      this.audioCtx = null;
    }
  }

  private requestIdrThrottled() {
    const now = performance.now();
    if (now - this.lastIdrRequestAt > 800) {
      this.lastIdrRequestAt = now;
      this.opts.onNeedIdr();
    }
  }

  private initVideo(codec: 'h264' | 'hevc') {
    if (typeof VideoDecoder === 'undefined') {
      this.opts.onError('WebCodecs VideoDecoder is not supported in this browser.');
      return;
    }
    try {
      this.videoDecoder?.close();
    } catch {
      // Ignore previous decoder close failure.
    }
    this.videoDecoder = new VideoDecoder({
      output: frame => {
        if (this.disposed) {
          frame.close();
          return;
        }
        if (this.opts.canvas.width !== frame.displayWidth || this.opts.canvas.height !== frame.displayHeight) {
          this.opts.canvas.width = frame.displayWidth;
          this.opts.canvas.height = frame.displayHeight;
        }
        this.ctx?.drawImage(frame, 0, 0, this.opts.canvas.width, this.opts.canvas.height);
        frame.close();
        if (!this.firstFrameEmitted) {
          this.firstFrameEmitted = true;
          this.opts.onFirstFrame?.();
        }
      },
      error: err => {
        if (this.disposed) return;
        this.awaitingKeyframe = true;
        this.requestIdrThrottled();
        console.warn('WebCodecs VideoDecoder error', err);
      },
    });

    const codecString = codec === 'hevc' ? 'hvc1.1.6.L120.90' : 'avc1.640028';
    try {
      this.videoDecoder.configure({
        codec: codecString,
        optimizeForLatency: true,
      });
    } catch {
      if (codec === 'h264') {
        this.videoDecoder.configure({codec: 'avc1.42E01E', optimizeForLatency: true});
      } else {
        this.opts.onError('Failed to configure HEVC WebCodecs decoder.');
      }
    }
  }

  private initAudio() {
    if (typeof AudioDecoder === 'undefined' || typeof AudioContext === 'undefined') return;
    this.audioCtx = new AudioContext({latencyHint: 'interactive', sampleRate: 48000});
    if (this.audioCtx.state === 'suspended') {
      this.opts.onAutoplayBlocked();
    }

    this.audioDecoder = new AudioDecoder({
      output: data => {
        if (this.disposed || !this.audioCtx) {
          data.close();
          return;
        }
        if (this.audioCtx.state === 'suspended') {
          data.close();
          return;
        }
        const channels = data.numberOfChannels;
        const frames = data.numberOfFrames;
        const buf = this.audioCtx.createBuffer(channels, frames, data.sampleRate);
        for (let ch = 0; ch < channels; ch++) {
          const out = new Float32Array(frames);
          data.copyTo(out, {planeIndex: ch, format: 'f32-planar'});
          buf.copyToChannel(out, ch);
        }
        data.close();

        const now = this.audioCtx.currentTime;
        if (this.nextAudioTime < now || this.nextAudioTime - now > 0.12) {
          this.nextAudioTime = now + 0.015;
        }
        const src = this.audioCtx.createBufferSource();
        src.buffer = buf;
        src.connect(this.audioCtx.destination);
        src.start(this.nextAudioTime);
        this.nextAudioTime += buf.duration;
      },
      error: err => {
        console.warn('WebCodecs AudioDecoder error', err);
      },
    });

    this.audioDecoder.configure({
      codec: 'opus',
      sampleRate: 48000,
      numberOfChannels: 2,
    });
  }
}
