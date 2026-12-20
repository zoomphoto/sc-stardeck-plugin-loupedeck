//! Optional browser-based Loupedeck Live S simulator (`--web` / `--simulate`).
//!
//! Draws the exact 5×3 touchscreen tiles, 2 push-dials, and 4 RGB buttons in a browser and injects
//! identical `SimInput` events into the host runtime—useful for macOS/Linux development without
//! hardware attached or for debugging on Windows.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};

use crate::driver::{DialId, HardwareEvent, KeyPos, PhysicalButton, Rgb};

const HTML: &str = include_str!("sim.html");
const MAX_LOGS: usize = 200;

#[derive(Clone, Debug)]
pub enum SimCommand {
    Hardware(HardwareEvent),
    SelectPage(String),
}

struct SimSnapshot {
    tiles: Vec<String>,
    buttons: [(String, Rgb); 4],
    dials: [String; 2],
    pages: Vec<String>,
    page: String,
    hardware: Option<String>,
    brightness: u8,
    logs: VecDeque<String>,
}

#[derive(Clone)]
pub struct SimHub {
    state: Arc<Mutex<SimSnapshot>>,
    broadcast: broadcast::Sender<String>,
    input_tx: mpsc::UnboundedSender<SimCommand>,
}

impl SimHub {
    #[must_use]
    pub fn new(
        pages: Vec<String>,
        button_labels: [String; 4],
        dial_labels: [String; 2],
        brightness: u8,
        input_tx: mpsc::UnboundedSender<SimCommand>,
    ) -> Self {
        let (tx, _) = broadcast::channel(256);
        let initial_page = pages.first().cloned().unwrap_or_default();
        let buttons = [
            (button_labels[0].clone(), Rgb::BLACK),
            (button_labels[1].clone(), Rgb::BLACK),
            (button_labels[2].clone(), Rgb::BLACK),
            (button_labels[3].clone(), Rgb::BLACK),
        ];
        Self {
            state: Arc::new(Mutex::new(SimSnapshot {
                tiles: vec![String::new(); 15],
                buttons,
                dials: dial_labels,
                pages,
                page: initial_page,
                hardware: None,
                brightness,
                logs: VecDeque::with_capacity(MAX_LOGS),
            })),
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

    pub fn set_status(&self, page: &str, hardware: Option<&str>, brightness: u8) {
        {
            let mut guard = self.state.lock().unwrap();
            guard.page = page.to_owned();
            guard.hardware = hardware.map(str::to_owned);
            guard.brightness = brightness;
        }
        let _ = self.broadcast.send(
            json!({
                "t": "status",
                "page": page,
                "hardware": hardware,
                "brightness": brightness,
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
                .with_state(self);
            let listener = tokio::net::TcpListener::bind(addr).await?;
            tracing::info!("Loupedeck Live S web simulator listening at http://{addr}/");
            axum::serve(listener, app).await?;
            Ok(())
        })
    }
}

async fn index() -> impl IntoResponse {
    Html(HTML)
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
        _ => None,
    }
}
