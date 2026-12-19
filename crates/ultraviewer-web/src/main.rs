use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use image::codecs::jpeg::JpegEncoder;
use image::{ColorType, ImageEncoder};
use md5::{Digest, Md5};
use rand::Rng;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use ultraviewer_protocol::input::{KeyboardKind, KeyboardMessage, MouseButton, MouseMessage};
use ultraviewer_protocol::registration::ClientRegistrationRequest;
use ultraviewer_protocol::session::{self, SessionConfiguration, SessionEvent, SessionHandle};
use ultraviewer_protocol::RelayIPv4Address;

static INDEX_HTML: &str = include_str!("../static/index.html");
static APP_JS: &str = include_str!("../static/app.js");
static STYLE_CSS: &str = include_str!("../static/style.css");
static MANIFEST_JSON: &str = include_str!("../static/manifest.json");
static SW_JS: &str = include_str!("../static/sw.js");
static ICON_SVG: &str = include_str!("../static/icon.svg");

#[derive(Clone)]
struct AppState {
    active_sessions: Arc<AtomicUsize>,
}

struct SessionGuard(Arc<AtomicUsize>);
impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Serialize)]
struct StatusResponse {
    active: usize,
    recommended_max: usize,
    level: &'static str,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientCmd {
    Connect { id: String, password: String },
    MouseMove { x: i32, y: i32 },
    MouseButton { button: String, x: i32, y: i32 },
    Wheel { delta: i16, x: i32, y: i32 },
    Key { down: bool, vk: u8, ch: u16 },
    Chat { text: String },
    Disconnect,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ServerMsg {
    Accepted {
        width: u32,
        height: u32,
        name: String,
        allows_input: bool,
    },
    Closed {
        reason: String,
    },
    Error {
        message: String,
    },
    Chat {
        text: String,
    },
}

fn primary_ipv4() -> RelayIPv4Address {
    let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") else {
        return RelayIPv4Address::from_octets([127, 0, 0, 1]);
    };
    if socket.connect("1.1.1.1:80").is_err() {
        return RelayIPv4Address::from_octets([127, 0, 0, 1]);
    }
    match socket.local_addr().map(|a| a.ip()) {
        Ok(std::net::IpAddr::V4(v4)) => RelayIPv4Address::from_octets(v4.octets()),
        _ => RelayIPv4Address::from_octets([127, 0, 0, 1]),
    }
}

fn build_registration() -> ClientRegistrationRequest {
    let mut rng = rand::thread_rng();
    let identity: [u8; 16] = rng.gen();
    let mac = format!(
        "02{:02X}{:02X}{:02X}{:02X}{:02X}",
        rng.gen::<u8>(),
        rng.gen::<u8>(),
        rng.gen::<u8>(),
        rng.gen::<u8>(),
        rng.gen::<u8>()
    );
    ClientRegistrationRequest {
        device_identity: Md5::digest(identity).iter().map(|b| format!("{b:02X}")).collect(),
        password: (0..8).map(|_| char::from(b'0' + rng.gen_range(0..10))).collect(),
        local_address: primary_ipv4(),
        computer_name_utf8_base64: base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            "UltraviewWeb-iOS",
        ),
        client_version: ultraviewer_protocol::CLIENT_VERSION.into(),
        mac_address: mac,
        disk_identity: String::new(),
        operating_system: "0|6|0|0|0|0".into(),
        installer_referral: 0,
        custom_password: String::new(),
        uses_proxy: false,
        quick_support_metadata: String::new(),
        user_name_wire_value: "WebViewer".into(),
        active_session_id: 0,
        process_session_id: 0,
        preferred_id_text: "0".into(),
        referral_id_text: "0".into(),
        automatic_update: 0,
        system_folder_creation_ticks: "0".into(),
        program_files_creation_ticks: "0".into(),
        system_volume_information_creation_ticks: "0".into(),
        license_context1: String::new(),
        license_context2: String::new(),
        captcha_token: String::new(),
    }
}

fn encode_bgra_to_frame_packet(width: usize, height: usize, bgra: &[u8], quality: u8) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || bgra.len() < width * height * 4 {
        return None;
    }
    let mut rgb = Vec::with_capacity(width * height * 3);
    for px in bgra[..width * height * 4].chunks_exact(4) {
        rgb.push(px[2]); // R
        rgb.push(px[1]); // G
        rgb.push(px[0]); // B
    }
    let mut packet = Vec::with_capacity(5 + (width * height) / 8);
    packet.push(0x01); // frame magic
    packet.extend_from_slice(&(width as u16).to_le_bytes());
    packet.extend_from_slice(&(height as u16).to_le_bytes());

    let mut cursor = Cursor::new(&mut packet);
    cursor.set_position(5);
    let encoder = JpegEncoder::new_with_quality(&mut cursor, quality);
    encoder
        .write_image(&rgb, width as u32, height as u32, ColorType::Rgb8.into())
        .ok()?;
    Some(packet)
}

async fn handle_ws(socket: WebSocket, state: AppState) {
    let (ws_tx, mut ws_rx) = socket.split();
    let ws_tx = Arc::new(Mutex::new(ws_tx));
    let mut active_handle: Option<SessionHandle> = None;
    let mut pump_task: Option<tokio::task::JoinHandle<()>> = None;

    while let Some(Ok(msg)) = ws_rx.next().await {
        let Message::Text(txt) = msg else { continue };
        let Ok(cmd) = serde_json::from_str::<ClientCmd>(&txt) else {
            continue;
        };

        match cmd {
            ClientCmd::Connect { id, password } => {
                if let Some(h) = active_handle.take() {
                    h.close().await;
                }
                if let Some(t) = pump_task.take() {
                    t.abort();
                }

                let clean_id: String = id.chars().filter(|c| !c.is_whitespace()).collect();
                let cfg = SessionConfiguration::new(build_registration(), 1920, 1080, "UltraviewWeb");
                match session::connect(cfg, &clean_id, password.trim()) {
                    Ok(mut streams) => {
                        active_handle = Some(streams.handle.clone());
                        let tx_clone = ws_tx.clone();
                        let counter = state.active_sessions.clone();
                        counter.fetch_add(1, Ordering::SeqCst);
                        pump_task = Some(tokio::spawn(async move {
                            let _guard = SessionGuard(counter);
                            let mut last_sent = tokio::time::Instant::now() - std::time::Duration::from_millis(100);
                            let min_interval = std::time::Duration::from_millis(66); // ~15 FPS cap for low-CPU hosts
                            loop {
                                tokio::select! {
                                    ev = streams.events.recv() => match ev {
                                        Some(SessionEvent::Accepted(peer)) => {
                                            let m = ServerMsg::Accepted {
                                                width: peer.width as u32,
                                                height: peer.height as u32,
                                                name: peer.display_name.unwrap_or_default(),
                                                allows_input: peer.allows_remote_input,
                                            };
                                            if let Ok(j) = serde_json::to_string(&m) {
                                                let _ = tx_clone.lock().await.send(Message::Text(j)).await;
                                            }
                                        }
                                        Some(SessionEvent::Chat(c)) => {
                                            let m = ServerMsg::Chat { text: c };
                                            if let Ok(j) = serde_json::to_string(&m) {
                                                let _ = tx_clone.lock().await.send(Message::Text(j)).await;
                                            }
                                        }
                                        Some(SessionEvent::Closed(err)) => {
                                            let m = ServerMsg::Closed { reason: format!("{err:?}") };
                                            if let Ok(j) = serde_json::to_string(&m) {
                                                let _ = tx_clone.lock().await.send(Message::Text(j)).await;
                                            }
                                            break;
                                        }
                                        None => break,
                                        _ => {}
                                    },
                                    changed = streams.frames.changed() => {
                                        if changed.is_err() { break; }
                                        let update = streams.frames.borrow_and_update().clone();
                                        if last_sent.elapsed() < min_interval {
                                            continue;
                                        }
                                        if let Some(up) = update {
                                            let b = &up.bitmap;
                                            if let Some(pkt) = encode_bgra_to_frame_packet(b.width, b.height, &b.bgra, 58) {
                                                last_sent = tokio::time::Instant::now();
                                                if tx_clone.lock().await.send(Message::Binary(pkt)).await.is_err() {
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }));
                    }
                    Err(e) => {
                        let m = ServerMsg::Error {
                            message: format!("Connect failed: {e}"),
                        };
                        if let Ok(j) = serde_json::to_string(&m) {
                            let _ = ws_tx.lock().await.send(Message::Text(j)).await;
                        }
                    }
                }
            }
            ClientCmd::MouseMove { x, y } => {
                if let Some(ref h) = active_handle {
                    let _ = h.send(MouseMessage::Move { w_param: 0, x, y }.encode()).await;
                }
            }
            ClientCmd::MouseButton { button, x, y } => {
                if let Some(ref h) = active_handle {
                    let _ = h.send(MouseMessage::Move { w_param: 0, x, y }.encode()).await;
                    let btn = match button.as_str() {
                        "left_down" => Some(MouseButton::LeftDown),
                        "left_up" => Some(MouseButton::LeftUp),
                        "left_dbl" => Some(MouseButton::LeftDoubleClick),
                        "right_down" => Some(MouseButton::RightDown),
                        "right_up" => Some(MouseButton::RightUp),
                        "middle_down" => Some(MouseButton::MiddleDown),
                        "middle_up" => Some(MouseButton::MiddleUp),
                        _ => None,
                    };
                    if let Some(b) = btn {
                        let l_param = MouseMessage::packed_position(x as i16, y as i16);
                        let _ = h
                            .send(MouseMessage::Button { button: b, w_param: 0, l_param }.encode())
                            .await;
                    }
                }
            }
            ClientCmd::Wheel { delta, x, y } => {
                if let Some(ref h) = active_handle {
                    let w_param = MouseMessage::wheel_w_param(delta, 0);
                    let l_param = MouseMessage::packed_position(x as i16, y as i16);
                    let _ = h
                        .send(MouseMessage::VerticalWheel { w_param, l_param }.encode())
                        .await;
                }
            }
            ClientCmd::Key { down, vk, ch } => {
                if let Some(ref h) = active_handle {
                    let msg = KeyboardMessage {
                        kind: if down { KeyboardKind::KeyDown } else { KeyboardKind::KeyUp },
                        virtual_key: vk,
                        scan_code: 0,
                        character: ch,
                        caps_lock_on: false,
                    };
                    let _ = h.send(msg.encode()).await;
                }
            }
            ClientCmd::Chat { text } => {
                if let Some(ref h) = active_handle {
                    let _ = h.send_chat(text).await;
                }
            }
            ClientCmd::Disconnect => {
                if let Some(h) = active_handle.take() {
                    h.close().await;
                }
                if let Some(t) = pump_task.take() {
                    t.abort();
                }
            }
        }
    }

    if let Some(h) = active_handle.take() {
        h.close().await;
    }
    if let Some(t) = pump_task.take() {
        t.abort();
    }
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, state))
}

async fn status_handler(State(state): State<AppState>) -> Json<StatusResponse> {
    let active = state.active_sessions.load(Ordering::SeqCst);
    let recommended_max = 3;
    let level = if active <= 1 {
        "ok"
    } else if active < recommended_max {
        "busy"
    } else {
        "full"
    };
    Json(StatusResponse {
        active,
        recommended_max,
        level,
    })
}

#[tokio::main]
async fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);

    let state = AppState {
        active_sessions: Arc::new(AtomicUsize::new(0)),
    };

    let app = Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        .route(
            "/app.js",
            get(|| async { (StatusCode::OK, [(header::CONTENT_TYPE, "application/javascript")], APP_JS) }),
        )
        .route(
            "/style.css",
            get(|| async { (StatusCode::OK, [(header::CONTENT_TYPE, "text/css")], STYLE_CSS) }),
        )
        .route(
            "/manifest.json",
            get(|| async { (StatusCode::OK, [(header::CONTENT_TYPE, "application/manifest+json")], MANIFEST_JSON) }),
        )
        .route(
            "/sw.js",
            get(|| async { (StatusCode::OK, [(header::CONTENT_TYPE, "application/javascript")], SW_JS) }),
        )
        .route(
            "/icon.svg",
            get(|| async { (StatusCode::OK, [(header::CONTENT_TYPE, "image/svg+xml")], ICON_SVG) }),
        )
        .route("/api/status", get(status_handler))
        .route("/ws", get(ws_handler))
        .with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    println!("UltraviewWeb PWA + Bridge running at http://0.0.0.0:{port}");
    println!("Open in iOS Safari -> Share -> Add to Home Screen");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
