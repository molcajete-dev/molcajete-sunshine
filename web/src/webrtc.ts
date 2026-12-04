import type {IceServerEntry, InputMessage} from './protocol';

export type WebRtcClientOptions = {
  videoEl: HTMLVideoElement;
  codec: 'h264' | 'hevc';
  audioEnabled: boolean;
  iceServers: IceServerEntry[];
  allowFallback: boolean;
  onSignalOffer: (sdp: string) => void;
  onSignalIce: (candidate: RTCIceCandidateInit | null) => void;
  onConnected: () => void;
  onFallback: (reason: string) => void;
  onError: (message: string) => void;
  onAutoplayBlocked: () => void;
};

const ICE_TIMEOUT_MS = 6000;

export class WebRtcClient {
  readonly pc: RTCPeerConnection;
  private readonly opts: WebRtcClientOptions;
  private readonly mediaStream = new MediaStream();
  private reliableChannel: RTCDataChannel;
  private realtimeChannel: RTCDataChannel;
  private connectTimer: number | undefined;
  private settled = false;
  private disposed = false;

  constructor(opts: WebRtcClientOptions) {
    this.opts = opts;
    this.pc = new RTCPeerConnection({
      iceServers: opts.iceServers,
    });

    this.reliableChannel = this.pc.createDataChannel('input-reliable', {ordered: true});
    this.realtimeChannel = this.pc.createDataChannel('input-realtime', {
      ordered: false,
      maxRetransmits: 0,
    });

    const videoTransceiver = this.pc.addTransceiver('video', {direction: 'recvonly'});
    this.preferVideoCodec(videoTransceiver, opts.codec);

    if (opts.audioEnabled) {
      this.pc.addTransceiver('audio', {direction: 'recvonly'});
    }

    this.pc.ontrack = event => {
      if (this.disposed) return;
      // Remote desktop favors latency over smoothness: ask for the smallest jitter buffer floor
      // the browser allows alongside server-side stream separation and zero playout-delay hints.
      try {
        event.receiver.jitterBufferTarget = 0;
      } catch {
        // Ignore browsers that reject or do not implement jitterBufferTarget.
      }
      this.mediaStream.addTrack(event.track);
      if (this.opts.videoEl.srcObject !== this.mediaStream) {
        this.opts.videoEl.srcObject = this.mediaStream;
      }
      this.tryPlay();
    };

    this.pc.onicecandidate = event => {
      if (this.disposed) return;
      this.opts.onSignalIce(event.candidate ? event.candidate.toJSON() : null);
    };

    this.pc.oniceconnectionstatechange = () => {
      if (this.disposed) return;
      const state = this.pc.iceConnectionState;
      if (state === 'failed') {
        this.triggerFailure('WebRTC ICE connection failed');
      }
    };

    this.pc.onconnectionstatechange = () => {
      if (this.disposed) return;
      const state = this.pc.connectionState;
      if (state === 'connected') {
        this.markConnected();
      } else if (state === 'failed') {
        this.triggerFailure('WebRTC peer connection failed');
      }
    };

    this.connectTimer = window.setTimeout(() => {
      if (!this.settled && !this.disposed) {
        this.triggerFailure('WebRTC negotiation timed out');
      }
    }, ICE_TIMEOUT_MS);
  }

  async start(): Promise<void> {
    const offer = await this.pc.createOffer();
    if (this.disposed) return;
    await this.pc.setLocalDescription(offer);
    if (this.disposed || !offer.sdp) return;
    this.opts.onSignalOffer(offer.sdp);
  }

  async setAnswer(sdp: string): Promise<void> {
    if (this.disposed) return;
    await this.pc.setRemoteDescription({type: 'answer', sdp});
  }

  async addIceCandidate(candidate: RTCIceCandidateInit | null): Promise<void> {
    if (this.disposed) return;
    if (!candidate) return;
    await this.pc.addIceCandidate(candidate);
  }

  sendReliable(msg: InputMessage): boolean {
    if (this.disposed || this.reliableChannel.readyState !== 'open') return false;
    try {
      this.reliableChannel.send(JSON.stringify(msg));
      return true;
    } catch {
      return false;
    }
  }

  sendRealtime(msg: InputMessage): boolean {
    if (this.disposed || this.realtimeChannel.readyState !== 'open') return false;
    try {
      this.realtimeChannel.send(JSON.stringify(msg));
      return true;
    } catch {
      return false;
    }
  }

  unmuteAudio() {
    this.opts.videoEl.muted = false;
    void this.opts.videoEl.play().catch(() => {});
  }

  dispose() {
    this.disposed = true;
    if (this.connectTimer !== undefined) {
      clearTimeout(this.connectTimer);
      this.connectTimer = undefined;
    }
    try {
      this.reliableChannel.close();
      this.realtimeChannel.close();
      this.pc.close();
    } catch {
      // Ignore cleanup errors during shutdown.
    }
    if (this.opts.videoEl.srcObject === this.mediaStream) {
      this.opts.videoEl.srcObject = null;
    }
  }

  private tryPlay() {
    const playPromise = this.opts.videoEl.play();
    if (!playPromise) return;
    void playPromise.catch(() => {
      if (this.disposed) return;
      this.opts.videoEl.muted = true;
      this.opts.onAutoplayBlocked();
      void this.opts.videoEl.play().catch(() => {});
    });
  }

  private markConnected() {
    if (this.settled) return;
    this.settled = true;
    if (this.connectTimer !== undefined) {
      clearTimeout(this.connectTimer);
      this.connectTimer = undefined;
    }
    this.opts.onConnected();
  }

  private triggerFailure(reason: string) {
    if (this.connectTimer !== undefined) {
      clearTimeout(this.connectTimer);
      this.connectTimer = undefined;
    }
    if (!this.settled && this.opts.allowFallback) {
      this.settled = true;
      this.opts.onFallback(reason);
      return;
    }
    this.settled = true;
    this.opts.onError(reason);
  }

  private preferVideoCodec(transceiver: RTCRtpTransceiver, codec: 'h264' | 'hevc') {
    if (typeof RTCRtpReceiver.getCapabilities !== 'function' || !transceiver.setCodecPreferences) {
      return;
    }
    const caps = RTCRtpReceiver.getCapabilities('video');
    if (!caps?.codecs?.length) return;
    const preferredMime = codec === 'hevc' ? 'video/h265' : 'video/h264';
    const preferred = caps.codecs.filter(c => c.mimeType.toLowerCase() === preferredMime);
    const rest = caps.codecs.filter(c => c.mimeType.toLowerCase() !== preferredMime);
    if (preferred.length > 0) {
      try {
        transceiver.setCodecPreferences([...preferred, ...rest]);
      } catch {
        // Ignore if browser rejects reordered preferences.
      }
    }
  }
}
