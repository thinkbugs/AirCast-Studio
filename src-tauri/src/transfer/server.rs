//! SnapDrop-compatible LAN transfer hub.
//!
//! The desktop is a peer in the room like any browser tab, but a headless one:
//! it appears in every client's peer list with `rtcSupported: false`, so a phone
//! that picks it sends files over the same WebSocket relay a pair of browsers
//! would use. That is the whole point of the feature — "发到本机" — and it needs
//! no WebRTC stack on this side: the relayed chunk protocol (`header`, binary
//! chunks, `partition`, `partition-received`) is enough to reassemble a file.
//!
//! Everything lives on one `0.0.0.0:<port>` listener: `/` serves the SnapDrop
//! page, `/server/webrtc` is the signalling socket, `/upload` accepts plain
//! multipart for any client that would rather POST, and `/media/<id>` serves the
//! projection library so a file sent to the hub is playable by anything on the LAN
//! that can name it.

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, DefaultBodyLimit, Multipart, Path as PathSeg, State,
    },
    http::{HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures_util::{SinkExt, StreamExt};
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tauri::Emitter;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, RwLock};
use tower_http::services::ServeDir;


/// The headless desktop peer. Clients never see this id; they see the name in
/// `peers`, which is why the home device keeps the plain device name while
/// browser tabs get a suffix — otherwise a phone would see two identical names.
const HUB_ID: &str = "aircast-studio";

pub type ConfigStore = Arc<RwLock<SnapdropConfig>>;

struct Peer {
    name: String,
    rtc_supported: bool,
    tx: mpsc::UnboundedSender<Message>,
}

type PeerMap = Arc<RwLock<HashMap<String, Peer>>>;

#[derive(Clone)]
struct AppState {
    peers: PeerMap,
    config: ConfigStore,
}

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();

/// One received file, from any of the three doors: relay, text, multipart.
fn notify_file(name: String, path: String, bytes: u64) {
    if let Some(app) = APP.get() {
        crate::transfer::notify_file(app, name, path, bytes);
    }
}

pub(crate) fn emit_to_ui(event: &str, payload: serde_json::Value) {
    if let Some(app) = APP.get() {
        let _ = app.emit(event, payload);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapdropConfig {
    // The frontend reads these as `deviceName` / `storageDir`; the aliases keep
    // a config file written before the rename readable.
    #[serde(alias = "device_name")]
    pub device_name: String,
    #[serde(alias = "storage_dir")]
    pub storage_dir: String,
    #[serde(alias = "lan_ip")]
    pub lan_ip: String,
    pub port: u16,
}

impl Default for SnapdropConfig {
    fn default() -> Self {
        Self {
            device_name: "AirCast Studio".to_string(),
            storage_dir: default_storage(),
            lan_ip: "127.0.0.1".to_string(),
            port: 7878,
        }
    }
}

#[cfg(windows)]
fn default_storage() -> String {
    if let Ok(home) = std::env::var("USERPROFILE") {
        return PathBuf::from(home)
            .join("Downloads")
            .join("AirCast Studio")
            .to_string_lossy()
            .to_string();
    }
    "C:\\Users\\Public\\Downloads\\AirCast Studio".to_string()
}

#[cfg(not(windows))]
fn default_storage() -> String {
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join("Downloads")
            .join("AirCast Studio")
            .to_string_lossy()
            .to_string();
    }
    "AirCast Studio".to_string()
}

/// A storage directory carried over from a Windows configuration file is not
/// a usable path on macOS/Linux (it would be a relative filename containing a
/// backslash), so replace it with the platform default instead of failing the
/// first upload with "无法创建存储目录".
#[cfg(not(windows))]
fn looks_like_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || path.starts_with("\\\\")
}

/// The app hands its config directory in when the server starts, so transfer
/// settings live beside the rest of this app's state.
static CONFIG_PATH: OnceLock<PathBuf> = OnceLock::new();

fn get_config_path() -> PathBuf {
    CONFIG_PATH
        .get()
        .cloned()
        .unwrap_or_else(|| PathBuf::from("transfer.json"))
}

pub fn load_config() -> SnapdropConfig {
    load_config_from(&get_config_path())
}

/// Read the transfer settings from a specific path, so the UI snapshot reads
/// the same `transfer.json` the running server writes. Without this the page
/// read a relative `transfer.json`, fell back to the default, and replaced a
/// directory the user had just picked.
pub fn load_config_from(config_path: &Path) -> SnapdropConfig {
    if config_path.exists() {
        if let Ok(content) = std::fs::read_to_string(config_path) {
            if let Ok(mut config) = serde_json::from_str::<SnapdropConfig>(&content) {
                #[cfg(not(windows))]
                if looks_like_windows_path(&config.storage_dir) {
                    config.storage_dir = default_storage();
                }
                return config;
            }
        }
    }
    SnapdropConfig::default()
}

pub fn save_config(config: &SnapdropConfig) -> Result<(), String> {
    write_config(&get_config_path(), config)
}

/// Write the transfer settings to the given path.
pub fn write_config(path: &Path, config: &SnapdropConfig) -> Result<(), String> {
    let config_path = path.to_path_buf();
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let content = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
    std::fs::write(&config_path, content).map_err(|e| e.to_string())?;
    Ok(())
}

fn generate_peer_id() -> String {
    uuid::Uuid::new_v4().to_string()[..8].to_string()
}

fn send_json(tx: &mpsc::UnboundedSender<Message>, value: serde_json::Value) {
    if let Ok(text) = serde_json::to_string(&value) {
        let _ = tx.send(Message::Text(text));
    }
}

// ------------------------------------------------------------------ sockets

async fn webrtc_handler(
    ws: WebSocketUpgrade,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, addr, state))
}

async fn handle_socket(socket: WebSocket, _addr: SocketAddr, state: AppState) {
    let peer_id = generate_peer_id();
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
    let (mut ws_tx, mut ws_rx) = socket.split();

    let pump = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if ws_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let device_name = state.config.read().await.device_name.clone();
    let own_name = format!("{} · {}", device_name, &peer_id[..4]);

    {
        let mut peers = state.peers.write().await;
        peers.insert(
            peer_id.clone(),
            Peer {
                name: own_name.clone(),
                rtc_supported: true,
                tx: tx.clone(),
            },
        );
    }

    send_json(
        &tx,
        serde_json::json!({
            "type": "display-name",
            "message": { "displayName": own_name, "deviceName": own_name }
        }),
    );

    // SnapDrop's client builds its peer list only from this message; without it
    // a phone sees an empty grid and has nobody to send to.
    {
        let peers = state.peers.read().await;
        let list: Vec<serde_json::Value> = peers
            .iter()
            .filter(|(id, _)| id.as_str() != peer_id)
            .map(|(id, peer)| {
                // The bundled client renders `peer.name.displayName`; a bare
                // string here leaves every row in its peer grid unlabelled.
                let name = if id == HUB_ID {
                    device_name.clone()
                } else {
                    peer.name.clone()
                };
                serde_json::json!({
                    "id": id,
                    "name": { "displayName": name, "deviceName": name },
                    "rtcSupported": peer.rtc_supported
                })
            })
            .collect();
        send_json(&tx, serde_json::json!({ "type": "peers", "peers": list }));
        let joined = serde_json::json!({
            "id": peer_id,
            "name": { "displayName": own_name, "deviceName": own_name },
            "rtcSupported": true
        });
        for (id, peer) in peers.iter() {
            if id.as_str() != peer_id {
                send_json(&peer.tx, serde_json::json!({ "type": "peer-joined", "peer": joined }));
            }
        }
    }

    // Binary chunks carry no recipient, so the last relayed text message's `to`
    // is what they belong to — that is how the SnapDrop client uses this socket.
    let mut last_to: Option<String> = None;

    while let Some(Ok(msg)) = ws_rx.next().await {
        match msg {
            Message::Text(text) => {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                match value.get("type").and_then(|v| v.as_str()).unwrap_or_default() {
                    "disconnect" => break,
                    "pong" => {}
                    _ => {
                        let Some(to) = value.get("to").and_then(|v| v.as_str()).map(str::to_string)
                        else {
                            continue;
                        };
                        last_to = Some(to.clone());
                        let mut relay = value.clone();
                        if let Some(obj) = relay.as_object_mut() {
                            obj.remove("to");
                            obj.insert("sender".into(), serde_json::json!(peer_id));
                        }
                        let peers = state.peers.read().await;
                        if let Some(recipient) = peers.get(&to) {
                            send_json(&recipient.tx, relay);
                        }
                    }
                }
            }
            Message::Binary(chunk) => {
                let Some(to) = last_to.clone() else { continue };
                let peers = state.peers.read().await;
                if let Some(recipient) = peers.get(&to) {
                    let _ = recipient.tx.send(Message::Binary(chunk));
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    {
        let mut peers = state.peers.write().await;
        peers.remove(&peer_id);
        for peer in peers.values() {
            send_json(
                &peer.tx,
                serde_json::json!({ "type": "peer-left", "peerId": peer_id }),
            );
        }
    }

    pump.abort();
}

// ------------------------------------------------------------- hub (this PC)

struct Incoming {
    name: String,
    path: PathBuf,
    file: tokio::fs::File,
    expected: u64,
    received: u64,
    reported: f64,
}

async fn reply(peers: &PeerMap, to: &Option<String>, value: serde_json::Value) {
    let Some(id) = to else { return };
    let map = peers.read().await;
    if let Some(peer) = map.get(id) {
        // Clients route relayed traffic by `sender`; a reply without it is
        // dropped as an unknown message type and the transfer never advances.
        let mut value = value;
        if let Some(obj) = value.as_object_mut() {
            obj.entry("sender")
                .or_insert_with(|| serde_json::json!(HUB_ID));
        }
        send_json(&peer.tx, value);
    }
}

async fn hub_loop(
    mut rx: mpsc::UnboundedReceiver<Message>,
    config: ConfigStore,
    peers: PeerMap,
) {
    let mut incoming: Option<Incoming> = None;
    // The relay stamps `sender` on every text message; binary chunks reuse it.
    let mut sender: Option<String> = None;

    while let Some(msg) = rx.recv().await {
        match msg {
            Message::Text(text) => {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                if let Some(from) = value.get("sender").and_then(|v| v.as_str()) {
                    sender = Some(from.to_string());
                }
                match value.get("type").and_then(|v| v.as_str()).unwrap_or_default() {
                    "header" => {
                        let name = value.get("name").and_then(|v| v.as_str()).unwrap_or("file");
                        let expected = value.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                        let dir = PathBuf::from(config.read().await.storage_dir.clone());
                        if let Err(error) = tokio::fs::create_dir_all(&dir).await {
                            eprintln!("[snapdrop] 无法创建存储目录：{error}");
                            continue;
                        }
                        let path = unique_path(&dir, &sanitize_file_name(name));
                        match tokio::fs::File::create(&path).await {
                            Ok(file) => {
                                incoming = Some(Incoming {
                                    name: path
                                        .file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_default(),
                                    path,
                                    file,
                                    expected,
                                    received: 0,
                                    reported: 0.0,
                                });
                                emit_to_ui(
                                    "snapdrop-progress",
                                    serde_json::json!({ "name": name, "progress": 0.0 }),
                                );
                                // An empty file has no chunk to check, so the
                                // byte-count finish never fires for it.
                                if expected == 0 {
                                    finish_file(&mut incoming, &peers, &sender).await;
                                }
                            }
                            Err(error) => eprintln!("[snapdrop] 无法创建文件：{error}"),
                        }
                    }
                    "partition" => {
                        // The sender waits for this before shipping the next
                        // partition; skipping it stalls the transfer.
                        reply(
                            &peers,
                            &sender,
                            serde_json::json!({
                                "type": "partition-received",
                                "offset": value.get("offset").cloned().unwrap_or_default()
                            }),
                        )
                        .await;
                        if let Some(state) = incoming.as_ref() {
                            if state.received >= state.expected {
                                finish_file(&mut incoming, &peers, &sender).await;
                            }
                        }
                    }
                    "text" => {
                        let body = value.get("text").and_then(|v| v.as_str()).unwrap_or_default();
                        let dir = PathBuf::from(config.read().await.storage_dir.clone());
                        let _ = tokio::fs::create_dir_all(&dir).await;
                        let path = dir.join("收到的文字.txt");
                        let stamp = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or_default();
                        let entry = format!("[{stamp}] {body}\n");
                        if let Ok(mut file) = tokio::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&path)
                            .await
                        {
                            let _ = file.write_all(entry.as_bytes()).await;
                        }
                        reply(
                            &peers,
                            &sender,
                            serde_json::json!({ "type": "transfer-complete" }),
                        )
                        .await;
                        notify_file(
                            "收到的文字.txt".to_string(),
                            path.to_string_lossy().to_string(),
                            entry.len() as u64,
                        );
                    }
                    _ => {}
                }
            }
            Message::Binary(chunk) => {
                let Some(state) = incoming.as_mut() else { continue };
                if state.file.write_all(&chunk).await.is_err() {
                    incoming = None;
                    continue;
                }
                state.received += chunk.len() as u64;
                let progress = if state.expected == 0 {
                    1.0
                } else {
                    (state.received as f64 / state.expected as f64).min(1.0)
                };
                if progress - state.reported >= 0.05 || progress >= 1.0 {
                    state.reported = progress;
                    reply(
                        &peers,
                        &sender,
                        serde_json::json!({ "type": "progress", "progress": progress }),
                    )
                    .await;
                    emit_to_ui(
                        "snapdrop-progress",
                        serde_json::json!({ "name": state.name, "progress": progress }),
                    );
                }
                // The bundled client does not send a closing `partition` when
                // the file ends mid-partition, so the partition arm alone would
                // leave the last file open (and the sender waiting forever).
                let complete = incoming
                    .as_ref()
                    .map(|state| state.expected > 0 && state.received >= state.expected)
                    .unwrap_or(false);
                if complete {
                    finish_file(&mut incoming, &peers, &sender).await;
                }
            }
            _ => {}
        }
    }
}

async fn finish_file(incoming: &mut Option<Incoming>, peers: &PeerMap, sender: &Option<String>) {
    let Some(mut state) = incoming.take() else { return };
    if let Err(error) = state.file.flush().await {
        eprintln!("[snapdrop] 写入失败：{error}");
        return;
    }
    drop(state.file);
    notify_file(
        state.name.clone(),
        state.path.to_string_lossy().to_string(),
        state.received,
    );
    reply(
        peers,
        sender,
        serde_json::json!({ "type": "transfer-complete" }),
    )
    .await;
}

fn sanitize_file_name(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("file")
        .trim()
        .to_string();
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "file".to_string()
    } else {
        cleaned
    }
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string());
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
    for index in 1..1000 {
        let file = match &ext {
            Some(ext) => format!("{stem} ({index}).{ext}"),
            None => format!("{stem} ({index})"),
        };
        let next = dir.join(file);
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{stem}-{}", uuid::Uuid::new_v4()))
}

// ------------------------------------------------------------------ upload

/// A guard, not a policy. The transfer page has no reason to refuse a two-hour
/// recording, so the multipart body limit is disabled on these routes and this
/// number is what stops a client that keeps sending from filling the disk.
const UPLOAD_BYTE_LIMIT: u64 = 16 * 1024 * 1024 * 1024;

/// Streams one multipart field to disk, refusing to exceed `limit`.
async fn field_to_file(
    field: &mut axum::extract::multipart::Field<'_>,
    path: &Path,
    limit: u64,
) -> Result<u64, (String, u64)> {
    let mut file = tokio::fs::File::create(path)
        .await
        .map_err(|error| (format!("无法写入文件：{error}"), 0u64))?;
    let mut written = 0u64;
    while let Some(chunk) = field.chunk().await.map_err(|error| (format!("{error}"), written))? {
        written += chunk.len() as u64;
        if written > limit {
            let _ = file.shutdown().await;
            return Err((format!("文件超过 {limit} 字节上限"), written));
        }
        file.write_all(&chunk)
            .await
            .map_err(|error| (format!("写入失败：{error}"), written))?;
    }
    file.flush()
        .await
        .map_err(|error| (format!("写入未落盘：{error}"), written))?;
    Ok(written)
}


/// `POST /upload` — the plain-multipart path for a client that will not use the
/// relay. Each chunk lands on disk as it arrives; the old version buffered the
/// whole body, which turned a 500 MB video into a 500 MB allocation.
///
/// The reply carries CORS headers because the client that asks "did it arrive?"
/// is a browser page on another origin: without them the bytes land and the
/// sender still sees a failed fetch, which is the worst possible answer to give
/// someone holding a folder of files.
async fn upload_file(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Response {
    let storage_dir = PathBuf::from(state.config.read().await.storage_dir.clone());

    if let Err(e) = tokio::fs::create_dir_all(&storage_dir).await {
        return with_cors(
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("无法创建存储目录：{e}"),
            )
                .into_response(),
        );
    }

    let mut saved_files = Vec::new();

    while let Ok(Some(mut field)) = multipart.next_field().await {
        let file_name = field.file_name().unwrap_or("unknown").to_string();
        let file_path = unique_path(&storage_dir, &sanitize_file_name(&file_name));
        let received = match field_to_file(&mut field, &file_path, UPLOAD_BYTE_LIMIT)
            .await
        {
            Ok(received) => received,
            Err((error, _)) => {
                let _ = tokio::fs::remove_file(&file_path).await;
                return with_cors((StatusCode::BAD_REQUEST, error).into_response());
            }
        };
        saved_files.push(file_name);
        notify_file(
            file_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            file_path.to_string_lossy().to_string(),
            received,
        );
    }

    with_cors((StatusCode::OK, format!("成功保存 {} 个文件", saved_files.len())).into_response())
}
fn with_cors(mut body: Response) -> Response {
    let headers = body.headers_mut();
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET,POST,HEAD,OPTIONS"),
    );
    body
}

/// The join code for the transfer page. SVG rather than PNG: it is one string
/// for the webview to show and needs no image encoder on this side.
pub fn generate_qr_code(url: &str) -> Result<String, String> {
    let code = QrCode::new(url.as_bytes()).map_err(|e| e.to_string())?;
    let svg = code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .dark_color(qrcode::render::svg::Color("#0a0e15"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build();
    Ok(format!(
        "data:image/svg+xml;base64,{}",
        base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            svg.as_bytes()
        )
    ))
}

pub struct Started {
    pub url: String,
    pub config: ConfigStore,
    shutdown: tokio::sync::oneshot::Sender<()>,
}

impl Started {
    /// Stops the listener. The socket closes on the next accept, which frees the
    /// port for a restart without waiting for anything.
    pub fn stop(self) {
        let _ = self.shutdown.send(());
    }
}

/// The whole listener's route table, kept apart from binding so a test can put it
/// on a real socket without a Tauri app handle.
fn hub_router(state: AppState, assets_dir: PathBuf) -> Router {
    // The body limit is disabled on the two POST routes: axum's 2 MiB default is
    // a memory guard for a buffered body, and these handlers never buffer one —
    // they stream to disk under `UPLOAD_BYTE_LIMIT`.
    Router::new()
        .route("/server/webrtc", get(webrtc_handler))
        .route(
            "/upload",
            post(upload_file).layer(DefaultBodyLimit::disable()),
        )
        .fallback_service(ServeDir::new(assets_dir))
        .with_state(state)
}

async fn preflight() -> Response {
    with_cors((StatusCode::NO_CONTENT, "").into_response())
}

/// Binds and starts serving. The returned task runs on whatever runtime this is
/// awaited from, so the caller must await it from a long-lived one — a private
/// runtime dropped right after `block_on` takes the listener with it.
pub async fn start_snapdrop_server(
    port: u16,
    assets_dir: PathBuf,
    app: tauri::AppHandle,
    config_path: PathBuf,
    device_name: Option<String>,
) -> Result<Started, String> {
    let _ = APP.set(app);
    let _ = CONFIG_PATH.set(config_path);

    let lan_ip = lan_ip();
    let mut saved = load_config();
    saved.lan_ip = lan_ip.clone();
    saved.port = port;
    if let Some(name) = device_name {
        if !name.trim().is_empty() {
            saved.device_name = name;
        }
    }
    let device_name = saved.device_name.clone();
    let _ = save_config(&saved);
    let config: ConfigStore = Arc::new(RwLock::new(saved));

    let peers: PeerMap = Arc::new(RwLock::new(HashMap::new()));
    let (hub_tx, hub_rx) = mpsc::unbounded_channel::<Message>();
    {
        let mut map = peers.write().await;
        map.insert(
            HUB_ID.to_string(),
            Peer {
                name: device_name,
                rtc_supported: false,
                tx: hub_tx,
            },
        );
    }
    tokio::spawn(hub_loop(hub_rx, config.clone(), peers.clone()));

    let url = format!("http://{}:{}", lan_ip, port);

    let state = AppState {
        peers: peers.clone(),
        config: config.clone(),
    };
    let app_router = hub_router(state, assets_dir);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|error| format!("无法监听端口 {port}：{error}"))?;

    let (shutdown, stopped) = tokio::sync::oneshot::channel();
    let stop_signal = async move {
        let _ = stopped.await;
    };

    tracing::info!("File transfer listening on {url}");

    tokio::spawn(async move {
        if let Err(error) = axum::serve(
            listener,
            app_router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(stop_signal)
        .await
        {
            tracing::warn!("File transfer stopped: {error}");
        }
    });

    Ok(Started {
        url,
        config,
        shutdown,
    })
}

/// The address a phone on the same LAN has to type. Taken from the routing
/// table rather than from an adapter list, so a Hyper-V or VPN adapter cannot
/// win just by being enumerated first.
pub fn lan_ip() -> String {
    let primary = crate::receiver::discovery::primary_interface();
    if !primary.is_unspecified() {
        return primary.to_string();
    }
    "127.0.0.1".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn load_config_from_reads_the_given_file_and_migrates_windows_storage() {
        let dir = temp_dir("aircast-transfer-config");
        let path = dir.join("transfer.json");
        let config = SnapdropConfig {
            device_name: "My Mac".into(),
            storage_dir: "/Users/example/Documents/Received".into(),
            lan_ip: "127.0.0.1".into(),
            port: 7879,
        };
        write_config(&path, &config).unwrap();
        let loaded = load_config_from(&path);
        assert_eq!(loaded.storage_dir, "/Users/example/Documents/Received");
        assert_eq!(loaded.port, 7879);

        let legacy = SnapdropConfig {
            storage_dir: "C:\\Users\\Public\\Downloads\\AirCast Studio".into(),
            ..config
        };
        write_config(&path, &legacy).unwrap();
        let migrated = load_config_from(&path);
        #[cfg(not(windows))]
        {
            assert!(!migrated.storage_dir.contains('\\'), "{}", migrated.storage_dir);
            assert!(migrated.storage_dir.ends_with("AirCast Studio"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn upload_writes_into_the_configured_storage_dir() {
        let storage = temp_dir("aircast-upload-target");
        let assets = temp_dir("aircast-upload-assets");
        let state = AppState {
            peers: Arc::new(RwLock::new(HashMap::new())),
            config: Arc::new(RwLock::new(SnapdropConfig {
                storage_dir: storage.to_string_lossy().to_string(),
                ..SnapdropConfig::default()
            })),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = hub_router(state, assets.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let body = "--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"hello.txt\"\r\nContent-Type: text/plain\r\n\r\nhello mac\r\n--B--\r\n";
        let request = format!(
            "POST /upload HTTP/1.1\r\nHost: {addr}\r\nContent-Type: multipart/form-data; boundary=B\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.contains("200 OK"), "{response}");
        assert_eq!(
            std::fs::read_to_string(storage.join("hello.txt")).unwrap(),
            "hello mac"
        );
        let _ = std::fs::remove_dir_all(&storage);
        let _ = std::fs::remove_dir_all(&assets);
    }
}
