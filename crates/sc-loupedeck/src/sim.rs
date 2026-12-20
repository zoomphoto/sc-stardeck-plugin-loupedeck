//! Built-in web preview, simulator, and visual layout editor (`--web` / `--editor` / `--simulate`).
//!
//! Serves an interactive browser UI for the 5×3 touchscreen, 2 push-dials, and 4 RGB buttons,
//! plus REST endpoints for editing pages, keys, physical buttons, dials, and device settings
//! with live hot-reload onto the Loupedeck Live S.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::config::Config;
use crate::driver::{DialId, HardwareEvent, KeyPos, PhysicalButton, Rgb};
use crate::layout::UserLayout;

const HTML: &str = include_str!("sim.html");
const MAX_LOGS: usize = 200;

pub enum SimCommand {
    Hardware(HardwareEvent),
    SelectPage(String),
    SelectPageById(String),
    ApplyLayout {
        layout: UserLayout,
        select_page_id: Option<String>,
        reply: oneshot::Sender<Result<String, String>>,
    },
    ResetLayout {
        reply: oneshot::Sender<Result<(UserLayout, String), String>>,
    },
    UpdateConfig {
        config: Config,
        reply: oneshot::Sender<Result<(), String>>,
    },
    ResetConfig {
        reply: oneshot::Sender<Result<Config, String>>,
    },
}

struct SimSnapshot {
    tiles: Vec<String>,
    buttons: [(String, Rgb); 4],
    dials: [String; 2],
    pages: Vec<String>,
    page: String,
    page_id: String,
    hardware: Option<String>,
    brightness: u8,
    logs: VecDeque<String>,
    layout: UserLayout,
    config: Config,
}

#[derive(Clone)]
pub struct SimHub {
    state: Arc<Mutex<SimSnapshot>>,
    catalog: Arc<Value>,
    bundle_dir: Arc<PathBuf>,
    config_path: Arc<PathBuf>,
    layout_path: Arc<PathBuf>,
    broadcast: broadcast::Sender<String>,
    input_tx: mpsc::UnboundedSender<SimCommand>,
}

impl SimHub {
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        bundle_dir: PathBuf,
        config_path: PathBuf,
        layout_path: PathBuf,
        catalog: Value,
        layout: UserLayout,
        config: Config,
        initial_page_id: String,
        input_tx: mpsc::UnboundedSender<SimCommand>,
    ) -> Self {
        let (tx, _) = broadcast::channel(256);
        let pages: Vec<String> = layout.pages.iter().map(|p| p.name.clone()).collect();
        let initial_page = layout
            .pages
            .iter()
            .find(|p| p.id == initial_page_id)
            .or_else(|| layout.pages.first())
            .map(|p| p.name.clone())
            .unwrap_or_default();

        let buttons = [
            (config.buttons.bottom_left.label.clone(), Rgb::BLACK),
            (config.buttons.top_right.label.clone(), Rgb::BLACK),
            (config.buttons.mid_right.label.clone(), Rgb::BLACK),
            (config.buttons.bottom_right.label.clone(), Rgb::BLACK),
        ];
        let dials = [config.dials.top.label.clone(), config.dials.bottom.label.clone()];
        let brightness = config.brightness;

        Self {
            state: Arc::new(Mutex::new(SimSnapshot {
                tiles: vec![String::new(); 15],
                buttons,
                dials,
                pages,
                page: initial_page,
                page_id: initial_page_id,
                hardware: None,
                brightness,
                logs: VecDeque::with_capacity(MAX_LOGS),
                layout,
                config,
            })),
            catalog: Arc::new(catalog),
            bundle_dir: Arc::new(bundle_dir),
            config_path: Arc::new(config_path),
            layout_path: Arc::new(layout_path),
            broadcast: tx,
            input_tx,
        }
    }

    pub fn set_tile(&self, pos: KeyPos, png_data_url: &str) {
        let idx = usize::from(pos.row) * 5 + usize::from(pos.col);
        {
            let mut guard = self.state.lock().unwrap();
            if idx < guard.tiles.len() {
                guard.tiles[idx] = png_data_url.to_owned();
            }
        }
        let _ = self.broadcast.send(
            json!({
                "t": "tile",
                "col": pos.col,
                "row": pos.row,
                "png": png_data_url,
            })
            .to_string(),
        );
    }

    pub fn set_button_color(&self, button: PhysicalButton, color: Rgb) {
        {
            let mut guard = self.state.lock().unwrap();
            guard.buttons[button.index()].1 = color;
        }
        let _ = self.broadcast.send(
            json!({
                "t": "button_color",
                "index": button.index(),
                "color": color.to_hex(),
            })
            .to_string(),
        );
    }

    pub fn set_status(&self, page: &str, page_id: &str, hardware: Option<&str>, brightness: u8) {
        {
            let mut guard = self.state.lock().unwrap();
            guard.page = page.to_owned();
            guard.page_id = page_id.to_owned();
            guard.hardware = hardware.map(str::to_owned);
            guard.brightness = brightness;
        }
        let _ = self.broadcast.send(
            json!({
                "t": "status",
                "page": page,
                "page_id": page_id,
                "hardware": hardware,
                "brightness": brightness,
            })
            .to_string(),
        );
    }

    pub fn set_layout(&self, layout: UserLayout, active_page_id: &str) {
        let pages: Vec<String> = layout.pages.iter().map(|p| p.name.clone()).collect();
        let active_name = layout
            .pages
            .iter()
            .find(|p| p.id == active_page_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        {
            let mut guard = self.state.lock().unwrap();
            guard.pages = pages.clone();
            guard.page = active_name.clone();
            guard.page_id = active_page_id.to_owned();
            guard.layout = layout.clone();
        }
        let _ = self.broadcast.send(
            json!({
                "t": "layout_updated",
                "pages": pages,
                "page": active_name,
                "page_id": active_page_id,
                "layout": layout,
            })
            .to_string(),
        );
    }

    pub fn set_config(&self, config: Config) {
        let button_labels = [
            config.buttons.bottom_left.label.clone(),
            config.buttons.top_right.label.clone(),
            config.buttons.mid_right.label.clone(),
            config.buttons.bottom_right.label.clone(),
        ];
        let dial_labels = [config.dials.top.label.clone(), config.dials.bottom.label.clone()];
        let buttons_json: Vec<Value>;
        {
            let mut guard = self.state.lock().unwrap();
            for (i, label) in button_labels.into_iter().enumerate() {
                guard.buttons[i].0 = label;
            }
            guard.dials = dial_labels.clone();
            guard.brightness = config.brightness;
            guard.config = config.clone();
            buttons_json = guard
                .buttons
                .iter()
                .map(|(label, color)| json!({ "label": label, "color": color.to_hex() }))
                .collect();
        }
        let _ = self.broadcast.send(
            json!({
                "t": "config_updated",
                "buttons": buttons_json,
                "dials": dial_labels,
                "brightness": config.brightness,
                "config": config,
            })
            .to_string(),
        );
    }

    pub fn push_log(&self, line: String) {
        {
            let mut guard = self.state.lock().unwrap();
            if guard.logs.len() >= MAX_LOGS {
                guard.logs.pop_front();
            }
            guard.logs.push_back(line.clone());
        }
        let _ = self
            .broadcast
            .send(json!({ "t": "log", "line": line }).to_string());
    }

    fn snapshot_json(&self) -> String {
        let guard = self.state.lock().unwrap();
        let buttons: Vec<Value> = guard
            .buttons
            .iter()
            .map(|(label, color)| json!({ "label": label, "color": color.to_hex() }))
            .collect();
        json!({
            "t": "snapshot",
            "tiles": guard.tiles,
            "buttons": buttons,
            "dials": guard.dials,
            "pages": guard.pages,
            "page": guard.page,
            "page_id": guard.page_id,
            "hardware": guard.hardware,
            "brightness": guard.brightness,
            "logs": guard.logs,
        })
        .to_string()
    }

    pub fn spawn_server(self, addr: SocketAddr) -> tokio::task::JoinHandle<Result<()>> {
        tokio::spawn(async move {
            let app = Router::new()
                .route("/", get(index))
                .route("/ws", get(ws_upgrade))
                .route("/api/state", get(get_state))
                .route("/api/catalog", get(get_catalog))
                .route("/api/icon", get(get_icon))
                .route("/api/layout", put(put_layout))
                .route("/api/layout/reset", post(reset_layout))
                .route("/api/config", put(put_config))
                .route("/api/config/reset", post(reset_config))
                .with_state(self);
            match tokio::net::TcpListener::bind(addr).await {
                Ok(listener) => {
                    tracing::info!("Loupedeck Live S web UI & editor listening at http://{addr}/");
                    axum::serve(listener, app).await?;
                }
                Err(err) => {
                    tracing::warn!(
                        "could not bind web UI on http://{addr}/ ({err}); continuing without web server"
                    );
                }
            }
            Ok(())
        })
    }
}

async fn index() -> impl IntoResponse {
    Html(HTML)
}

async fn get_state(State(hub): State<SimHub>) -> Json<Value> {
    let guard = hub.state.lock().unwrap();
    Json(json!({
        "layout": guard.layout,
        "config": guard.config,
        "active_page": guard.page,
        "active_page_id": guard.page_id,
        "hardware": guard.hardware,
        "brightness": guard.brightness,
        "config_path": hub.config_path.display().to_string(),
        "layout_path": hub.layout_path.display().to_string(),
    }))
}

async fn get_catalog(State(hub): State<SimHub>) -> Json<Value> {
    Json((*hub.catalog).clone())
}

#[derive(Deserialize)]
struct IconQuery {
    id: String,
}

async fn get_icon(State(hub): State<SimHub>, Query(query): Query<IconQuery>) -> impl IntoResponse {
    let id = query.id.trim().trim_start_matches("sc:");
    if id.is_empty()
        || id.contains("..")
        || id.contains('\\')
        || id.starts_with('/')
        || id.contains('\0')
    {
        return (StatusCode::BAD_REQUEST, "invalid icon id").into_response();
    }
    let path = hub
        .bundle_dir
        .join("imgs")
        .join("icons")
        .join(format!("{id}.svg"));
    match std::fs::read(&path) {
        Ok(bytes) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "image/svg+xml; charset=utf-8")],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "icon not found").into_response(),
    }
}

#[derive(Deserialize)]
struct LayoutUpdateRequest {
    layout: UserLayout,
    #[serde(default)]
    select_page_id: Option<String>,
}

async fn put_layout(
    State(hub): State<SimHub>,
    Json(req): Json<LayoutUpdateRequest>,
) -> impl IntoResponse {
    let (tx, rx) = oneshot::channel();
    if hub
        .input_tx
        .send(SimCommand::ApplyLayout {
            layout: req.layout.clone(),
            select_page_id: req.select_page_id,
            reply: tx,
        })
        .is_err()
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "host stopped" })),
        )
            .into_response();
    }
    match rx.await {
        Ok(Ok(active_page_id)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "active_page_id": active_page_id,
                "layout": req.layout,
            })),
        )
            .into_response(),
        Ok(Err(err)) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "host dropped reply" })),
        )
            .into_response(),
    }
}

async fn reset_layout(State(hub): State<SimHub>) -> impl IntoResponse {
    let (tx, rx) = oneshot::channel();
    if hub
        .input_tx
        .send(SimCommand::ResetLayout { reply: tx })
        .is_err()
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "host stopped" })),
        )
            .into_response();
    }
    match rx.await {
        Ok(Ok((layout, active_page_id))) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "layout": layout,
                "active_page_id": active_page_id,
            })),
        )
            .into_response(),
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "host dropped reply" })),
        )
            .into_response(),
    }
}

async fn put_config(State(hub): State<SimHub>, Json(config): Json<Config>) -> impl IntoResponse {
    let (tx, rx) = oneshot::channel();
    if hub
        .input_tx
        .send(SimCommand::UpdateConfig {
            config: config.clone(),
            reply: tx,
        })
        .is_err()
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "host stopped" })),
        )
            .into_response();
    }
    match rx.await {
        Ok(Ok(())) => (StatusCode::OK, Json(json!({ "ok": true, "config": config }))).into_response(),
        Ok(Err(err)) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "host dropped reply" })),
        )
            .into_response(),
    }
}

async fn reset_config(State(hub): State<SimHub>) -> impl IntoResponse {
    let (tx, rx) = oneshot::channel();
    if hub
        .input_tx
        .send(SimCommand::ResetConfig { reply: tx })
        .is_err()
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "host stopped" })),
        )
            .into_response();
    }
    match rx.await {
        Ok(Ok(config)) => {
            (StatusCode::OK, Json(json!({ "ok": true, "config": config }))).into_response()
        }
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "host dropped reply" })),
        )
            .into_response(),
    }
}

async fn ws_upgrade(ws: WebSocketUpgrade, State(hub): State<SimHub>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, hub))
}

async fn handle_socket(socket: WebSocket, hub: SimHub) {
    let (mut sink, mut stream) = socket.split();
    if sink
        .send(Message::Text(hub.snapshot_json().into()))
        .await
        .is_err()
    {
        return;
    }

    let mut rx = hub.broadcast.subscribe();
    let writer = tokio::spawn(async move {
        while let Ok(msg) = rx.recv().await {
            if sink.send(Message::Text(msg.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(Message::Text(text))) = stream.next().await {
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Some(cmd) = parse_browser_command(&val) {
            let _ = hub.input_tx.send(cmd);
        }
    }

    writer.abort();
}

fn parse_browser_command(val: &Value) -> Option<SimCommand> {
    match val["t"].as_str()? {
        "key" => {
            let col = u8::try_from(val["col"].as_u64()?).ok()?;
            let row = u8::try_from(val["row"].as_u64()?).ok()?;
            let pos = KeyPos::new(col, row)?;
            let (x, y) = pos.tile_origin();
            let down = val["down"].as_bool()?;
            let ev = if down {
                HardwareEvent::TouchDown {
                    touch_id: 250,
                    x: x + 40,
                    y: y + 40,
                    key: Some(pos),
                }
            } else {
                HardwareEvent::TouchUp {
                    touch_id: 250,
                    x: x + 40,
                    y: y + 40,
                    key: Some(pos),
                }
            };
            Some(SimCommand::Hardware(ev))
        }
        "button" => {
            let idx = val["index"].as_u64()? as usize;
            let button = *PhysicalButton::ALL.get(idx)?;
            let pressed = val["down"].as_bool()?;
            Some(SimCommand::Hardware(HardwareEvent::Button {
                button,
                pressed,
            }))
        }
        "dial_press" => {
            let dial = match val["index"].as_u64()? {
                0 => DialId::Top,
                1 => DialId::Bottom,
                _ => return None,
            };
            let pressed = val["down"].as_bool()?;
            Some(SimCommand::Hardware(HardwareEvent::DialPress {
                dial,
                pressed,
            }))
        }
        "dial_rotate" => {
            let dial = match val["index"].as_u64()? {
                0 => DialId::Top,
                1 => DialId::Bottom,
                _ => return None,
            };
            let delta = i8::try_from(val["delta"].as_i64()?).ok()?;
            Some(SimCommand::Hardware(HardwareEvent::DialRotate {
                dial,
                delta,
            }))
        }
        "select_page" => Some(SimCommand::SelectPage(val["name"].as_str()?.to_owned())),
        "select_page_id" => Some(SimCommand::SelectPageById(val["id"].as_str()?.to_owned())),
        _ => None,
    }
}
