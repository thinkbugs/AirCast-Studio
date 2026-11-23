export interface Device {
  id: string;
  name: string;
  host: string;
  port: number;
  type: "airplay" | "raop";
  features: string;
  model?: string;
}

export interface StreamStats {
  /** Measured output rate of the video pump. */
  fps: number;
  /** Megabits per second actually sent. */
  bitrate: number;
  /** Capture-to-last-packet delay in milliseconds. */
  latency: number;
  resolution: string;
  codec: string;
  /** The session is an AirPlay speaker cast and has no video side. */
  audioOnly: boolean;
  duration: number;
  framesCaptured: number;
  /** Capture ticks skipped because the encoder had not drained its backlog. */
  framesDropped: number;
  /** Pictures the receiver did not take in time, so they were dropped. */
  framesStalled: number;
  bytesSent: number;
  audioFramesSent: number;
  running: boolean;
  /** The capture source attached but handed back black frames. */
  captureBlank: boolean;
  /** Set when the session ended because of a failure. */
  error: string | null;
}

/** One attached display the capture layer can mirror, as `list_capture_sources` reports it. */
export interface CaptureSource {
  id: string;
  label: string;
  adapter: string;
  width: number;
  height: number;
  x: number;
  y: number;
  primary: boolean;
  rotation: number;
  /** Display adapter description, e.g. "AMD Radeon R5 220". */
  driver: string;
  /** The output comes from a software adapter (virtual display). */
  virtualDisplay: boolean;
}

export type Resolution = "native" | "1080p" | "720p" | "480p";
export type EncoderChoice = "auto" | "nvenc" | "qsv" | "x264";

/** The virtual extended display managed from Settings. */
export interface VirtualDisplayStatus {
  installed: boolean;
  enabled: boolean;
  attached: boolean;
  /** Raw PnP status: OK, Error, Unknown, … */
  deviceStatus: string;
  problemCode: number | null;
  needsRestart: boolean;
  /** The VDD output when it is attached to the desktop. */
  display: CaptureSource | null;
  installDir: string;
  driverVersion: string;
  /** Another driver operation is currently running. */
  busy: boolean;
}

/** One resolution the extended screen itself advertises. */
export interface DisplayMode {
  width: number;
  height: number;
  refreshHz: number;
  bitsPerPixel: number;
  current: boolean;
}

export interface StreamSettings {
  fps: number;
  /** Bits per second. */
  bitrate: number;
  audio: boolean;
  resolution: Resolution;
  encoder: EncoderChoice;
  /** Capture source id, or "primary". */
  source: string;
}

export type AppState = "idle" | "discovering" | "connecting" | "streaming" | "error";

/** A DLNA renderer, as `renderers`/`scan_renderers` report it. */
export interface RendererInfo {
  id: string;
  name: string;
  model: string;
  manufacturer: string;
  baseUrl: string;
  /** It publishes AVTransport, so a cast can reach it. */
  castable: boolean;
  reachable: boolean;
  error: string | null;
  playing: boolean;
}

/** Playback on one renderer, read back from the device itself. */
export interface CastStatus {
  rendererId: string;
  title: string;
  uri: string;
  /** PLAYING | PAUSED_PLAYBACK | STOPPED | NO_MEDIA_PRESENT | unknown */
  state: string;
  seconds: number;
  totalSeconds: number;
  bytesServed: number;
  active: boolean;
  error: string | null;
}

/** A local file the media server will hand to a renderer over HTTP. */
export interface OfferedFile {
  path: string;
  title: string;
  url: string;
  mime: string;
  size: number;
}

/** The annotation overlay: whether it is on screen, and whether it lets the
 *  mouse fall through to the desktop underneath. */
export interface AnnotationState {
  open: boolean;
  passthrough: boolean;
}

/** The AirPlay receiver, as `receiver_status` reports it. */
export interface ReceiverStatus {
  name: string;
  /** `<MAC>@<name>` — the RAOP service instance. */
  service: string;
  host: string;
  address: string;
  port: number;
  connected: boolean;
  packets: number;
  frames: number;
  seconds: number;
  missing: number;
  resendRequests: number;
  volumeDb: number;
  lastPeer: string | null;
  lastCodec: string | null;
  paired: boolean;
  fairplay: boolean;
  mirroring: boolean;
  mirrorFrames: number;
  mirrorKeyframes: number;
  mirrorBytes: number;
  mirrorWidth: number;
  mirrorHeight: number;
  mirrorLatencyMs: number;
  mirrorLatencyMaxMs: number;
  mirrorDriftMs: number;
  mirrorDriftMaxMs: number;
  mirrorGapMaxMs: number;
  mirrorGapAvgMs: number;
  mirrorPipelineMs: number;
  mirrorDrops: number;
}

export interface ReceiverSettings {
  name: string;
  port: number;
}

/** The browser extension's mirror channel, as `browser_status` reports it. */
export interface BrowserStatus {
  name: string;
  listening: boolean;
  port: number;
  /** `<address>:<port>` of the WebSocket. */
  address: string;
  /** The six-digit token the extension must present. */
  code: string;
  /** A ready-to-paste `ws://<address>:<port>/stream?token=<code>`. */
  url: string;
  connected: boolean;
  peer: string | null;
  frames: number;
  keyframes: number;
  videoBytes: number;
  audioBytes: number;
  width: number;
  height: number;
  drops: number;
}

/** The UPnP renderer, as `dlna_status` reports it. */
export interface DlnaStatus {
  name: string;
  /** Where a control point finds this device's description. */
  location: string;
  port: number;
  phase: string;
  position: number;
  duration: number;
  volume: number;
  uri: string | null;
  error: string | null;
}

/** The LAN transfer server, as `transfer_status` reports it. */
export interface TransferStatus {
  running: boolean;
  url: string | null;
  /** data: URL of the QR code for `url`. */
  qr: string | null;
  deviceName: string;
  storageDir: string;
  port: number;
  /** Other AirCast Studio instances currently advertising the file service. */
  peers: FilePeer[];
}

export interface FilePeer {
  id: string;
  name: string;
  host: string;
  port: number;
}

export interface ReceivedFile {
  name: string;
  path: string;
  bytes: number;
  /** Milliseconds since the Unix epoch. */
  at: number;
}

export interface TransferSnapshot {
  status: TransferStatus;
  received: ReceivedFile[];
}

/** One monitor the receiving stage can be placed on. */
export interface MonitorInfo {
  index: number;
  name: string;
  width: number;
  height: number;
  primary: boolean;
}
