//! Native USB Serial driver for the Loupedeck Live S (firmware v0.2.x+).
//!
//! Hardware layout (VID `0x2EC2`, PID `0x0006`):
//! - Center touchscreen: `480×270` continuous LCD (`RGB565` little-endian), displaying a `5×3`
//!   grid of `80×80` tiles with `10px` spacing (`x = 18 + col * 90`, `y = 5 + row * 90`).
//! - 2 pushable rotary encoders on the left stack: top-left (`0x01`) and middle-left (`0x02`).
//! - 4 tactile RGB buttons: bottom-left (`0x07`) and 3 down the right stack (`0x08`..=`0x0a`).
//!
//! Transport:
//! Modern Loupedeck firmware speaks a lightweight binary protocol framed inside RFC 6455-style
//! binary WebSocket frames (`0x82`) over USB CDC ACM serial after a static HTTP Upgrade handshake.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serialport::{SerialPort, SerialPortType};
use thiserror::Error;
use tokio::sync::mpsc;

pub const VENDOR_ID_LOUPEDECK: u16 = 0x2ec2;
pub const PRODUCT_ID_LIVE_S: u16 = 0x0006;

pub const SCREEN_WIDTH: u16 = 480;
pub const SCREEN_HEIGHT: u16 = 270;
pub const GRID_COLS: u8 = 5;
pub const GRID_ROWS: u8 = 3;
pub const TILE_SIZE: u16 = 80;
pub const TILE_PITCH: u16 = 90;
pub const TILE_X_PADDING: u16 = 18;
pub const TILE_Y_PADDING: u16 = 5;
pub const VISIBLE_X_MIN: u16 = 15;
pub const VISIBLE_X_MAX: u16 = 465;

pub const MAX_BRIGHTNESS: u8 = 10;

const BAUD_RATE: u32 = 256_000;
const WS_UPGRADE_HEADER: &[u8] = b"GET /index.html\nHTTP/1.1\nConnection: Upgrade\nUpgrade: websocket\nSec-WebSocket-Key: 123abc\n\n";
const WS_UPGRADE_RESPONSE: &[u8] = b"HTTP/1.1";
const WS_CLOSE_FRAME: &[u8] = &[0x88, 0x80, 0x00, 0x00, 0x00, 0x00];
const DISPLAY_MAIN_ID: [u8; 2] = [0x00, b'M'];

pub mod cmd {
    pub const BUTTON_PRESS: u8 = 0x00;
    pub const KNOB_ROTATE: u8 = 0x01;
    pub const SET_COLOR: u8 = 0x02;
    pub const SERIAL: u8 = 0x03;
    pub const VERSION: u8 = 0x07;
    pub const SET_BRIGHTNESS: u8 = 0x09;
    pub const DRAW: u8 = 0x0f;
    pub const FRAMEBUFF: u8 = 0x10;
    pub const SET_VIBRATION: u8 = 0x1b;
    pub const TOUCH: u8 = 0x4d;
    pub const TOUCH_END: u8 = 0x6d;
}

pub mod wire_id {
    pub const KNOB_TOP_LEFT: u8 = 0x01;
    pub const KNOB_MID_LEFT: u8 = 0x02;
    pub const BUTTON_0: u8 = 0x07; // bottom-left
    pub const BUTTON_1: u8 = 0x08; // top-right
    pub const BUTTON_2: u8 = 0x09; // mid-right
    pub const BUTTON_3: u8 = 0x0a; // bottom-right
}

/// Tactile vibration waveforms supported by Loupedeck hardware.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Haptic {
    Short = 0x01,
    SharpClick = 0x05,
    Medium = 0x0a,
    Long = 0x0f,
    Buzz = 0x70,
}

/// The two rotary push-dials on the left side of the Live S.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DialId {
    Top = 0,
    Bottom = 1,
}

impl DialId {
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[must_use]
    pub const fn from_wire(id: u8) -> Option<Self> {
        match id {
            wire_id::KNOB_TOP_LEFT => Some(Self::Top),
            wire_id::KNOB_MID_LEFT => Some(Self::Bottom),
            _ => None,
        }
    }
}

/// The four physical RGB buttons on the Live S (bottom-left = 0, right stack top-to-bottom = 1..=3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PhysicalButton {
    BottomLeft = 0,
    TopRight = 1,
    MidRight = 2,
    BottomRight = 3,
}

impl PhysicalButton {
    pub const ALL: [Self; 4] = [
        Self::BottomLeft,
        Self::TopRight,
        Self::MidRight,
        Self::BottomRight,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[must_use]
    pub const fn wire_id(self) -> u8 {
        match self {
            Self::BottomLeft => wire_id::BUTTON_0,
            Self::TopRight => wire_id::BUTTON_1,
            Self::MidRight => wire_id::BUTTON_2,
            Self::BottomRight => wire_id::BUTTON_3,
        }
    }

    #[must_use]
    pub const fn from_wire(id: u8) -> Option<Self> {
        match id {
            wire_id::BUTTON_0 => Some(Self::BottomLeft),
            wire_id::BUTTON_1 => Some(Self::TopRight),
            wire_id::BUTTON_2 => Some(Self::MidRight),
            wire_id::BUTTON_3 => Some(Self::BottomRight),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BLACK: Self = Self::new(0, 0, 0);

    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    #[must_use]
    pub fn from_hex(hex: &str) -> Option<Self> {
        let hex = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
        if hex.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some(Self { r, g, b })
    }

    #[must_use]
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

/// Grid position `(col, row)` on the 5×3 touchscreen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyPos {
    pub col: u8,
    pub row: u8,
}

impl KeyPos {
    #[must_use]
    pub const fn new(col: u8, row: u8) -> Option<Self> {
        if col < GRID_COLS && row < GRID_ROWS {
            Some(Self { col, row })
        } else {
            None
        }
    }

    /// Top-left pixel origin of this key's `80×80` tile on the `480×270` screen.
    #[must_use]
    pub const fn tile_origin(self) -> (u16, u16) {
        (
            TILE_X_PADDING + (self.col as u16) * TILE_PITCH,
            TILE_Y_PADDING + (self.row as u16) * TILE_PITCH,
        )
    }

    #[must_use]
    pub fn hit_test(x: u16, y: u16) -> Option<Self> {
        if !(VISIBLE_X_MIN..VISIBLE_X_MAX).contains(&x) || y >= SCREEN_HEIGHT {
            return None;
        }
        let col = ((x - VISIBLE_X_MIN) / TILE_PITCH) as u8;
        let row = (y / TILE_PITCH) as u8;
        Self::new(col, row)
    }
}

/// High-level events emitted by the Loupedeck Live S hardware.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HardwareEvent {
    Connected {
        port: String,
    },
    Disconnected {
        reason: String,
    },
    TouchDown {
        touch_id: u8,
        x: u16,
        y: u16,
        key: Option<KeyPos>,
    },
    TouchMove {
        touch_id: u8,
        x: u16,
        y: u16,
        key: Option<KeyPos>,
    },
    TouchUp {
        touch_id: u8,
        x: u16,
        y: u16,
        key: Option<KeyPos>,
    },
    Button {
        button: PhysicalButton,
        pressed: bool,
    },
    DialPress {
        dial: DialId,
        pressed: bool,
    },
    DialRotate {
        dial: DialId,
        delta: i8,
    },
}

/// Outbound commands queued to the hardware writer thread.
#[derive(Clone, Debug)]
pub enum HardwareCommand {
    /// Draw an `80×80` RGB565-LE tile (12,800 bytes) into the framebuffer.
    DrawTile {
        key: KeyPos,
        rgb565: Arc<[u8]>,
        refresh: bool,
    },
    /// Clear the entire `480×270` screen to black and refresh.
    ClearScreen,
    /// Flush the display framebuffer to the LCD panel.
    Refresh,
    /// Set one of the 4 physical button RGB LEDs.
    SetButtonColor { button: PhysicalButton, color: Rgb },
    /// Set display brightness (`0..=10`).
    SetBrightness(u8),
    /// Trigger haptic feedback pulse.
    Vibrate(Haptic),
}

#[derive(Debug, Clone)]
pub struct DiscoveredPort {
    pub path: String,
    pub vid: u16,
    pub pid: u16,
    pub serial_number: Option<String>,
    pub product: Option<String>,
}

#[derive(Debug, Error)]
pub enum DriverError {
    #[error("no Loupedeck Live S found on USB serial (VID 0x2EC2, PID 0x0006)")]
    NotFound,
    #[error("serial port error: {0}")]
    Serial(#[from] serialport::Error),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("Loupedeck WebSocket-over-serial handshake failed: {0}")]
    Handshake(String),
}

/// Discovers attached Loupedeck Live S serial ports (VID `0x2EC2`, PID `0x0006`).
pub fn discover_live_s() -> Result<Vec<DiscoveredPort>, DriverError> {
    let ports = serialport::available_ports()?;
    let mut found = Vec::new();
    for info in ports {
        if let SerialPortType::UsbPort(usb) = info.port_type {
            if usb.vid == VENDOR_ID_LOUPEDECK && usb.pid == PRODUCT_ID_LIVE_S {
                found.push(DiscoveredPort {
                    path: info.port_name,
                    vid: usb.vid,
                    pid: usb.pid,
                    serial_number: usb.serial_number,
                    product: usb.product,
                });
            }
        }
    }
    Ok(found)
}

/// Lists all USB serial ports visible to the OS (useful for diagnostics on Windows).
pub fn list_usb_ports() -> Vec<String> {
    serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .map(|p| match p.port_type {
            SerialPortType::UsbPort(usb) => format!(
                "{} (VID:{:04x} PID:{:04x} product={:?})",
                p.port_name, usb.vid, usb.pid, usb.product
            ),
            other => format!("{} ({other:?})", p.port_name),
        })
        .collect()
}

/// Wraps a Loupedeck command payload in the binary WebSocket-over-serial frame header.
#[must_use]
pub fn frame_outbound(command: u8, tx_id: u8, payload: &[u8]) -> Vec<u8> {
    let inner_len = 3 + payload.len();
    let len_byte = inner_len.min(0xff) as u8;

    let header_len = if inner_len > 0x7d { 14 } else { 6 };
    let mut out = Vec::with_capacity(header_len + inner_len);

    if inner_len > 0x7d {
        out.push(0x82);
        out.push(0xff);
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        out.extend_from_slice(&(inner_len as u32).to_be_bytes());
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    } else {
        out.push(0x82);
        out.push(0x80 + inner_len as u8);
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    }

    out.push(len_byte);
    out.push(command);
    out.push(tx_id);
    out.extend_from_slice(payload);
    out
}

/// Builds a `FRAMEBUFF` (`0x10`) payload for a rectangle on the `480×270` main display.
#[must_use]
pub fn build_framebuff_payload(x: u16, y: u16, width: u16, height: u16, rgb565: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(10 + rgb565.len());
    payload.extend_from_slice(&DISPLAY_MAIN_ID);
    payload.extend_from_slice(&x.to_be_bytes());
    payload.extend_from_slice(&y.to_be_bytes());
    payload.extend_from_slice(&width.to_be_bytes());
    payload.extend_from_slice(&height.to_be_bytes());
    payload.extend_from_slice(rgb565);
    payload
}

/// Streaming parser for `0x82 <len> <payload...>` frames emitted by Loupedeck firmware.
#[derive(Default)]
pub struct InboundParser {
    buf: Vec<u8>,
}

impl InboundParser {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(bytes);
        let mut frames = Vec::new();
        loop {
            let Some(pos) = self.buf.iter().position(|&b| b == 0x82) else {
                self.buf.clear();
                break;
            };
            if pos > 0 {
                self.buf.drain(..pos);
            }
            if self.buf.len() < 2 {
                break;
            }
            let frame_len = self.buf[1] as usize;
            let expected_end = 2 + frame_len;
            if self.buf.len() < expected_end {
                break;
            }
            frames.push(self.buf[2..expected_end].to_vec());
            self.buf.drain(..expected_end);
        }
        frames
    }
}

/// Decoded inbound Loupedeck message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodedPacket {
    Ack {
        command: u8,
        tx_id: u8,
    },
    Button {
        wire_id: u8,
        pressed: bool,
    },
    KnobRotate {
        wire_id: u8,
        delta: i8,
    },
    Touch {
        ended: bool,
        x: u16,
        y: u16,
        touch_id: u8,
    },
    Other {
        command: u8,
        tx_id: u8,
    },
}

/// Parses one unframed Loupedeck inner message (`[len, cmd, tx_id, body...]`).
#[must_use]
pub fn decode_packet(raw: &[u8]) -> Option<DecodedPacket> {
    if raw.len() < 3 {
        return None;
    }
    let msg_len = (raw[0] as usize).min(raw.len());
    let command = raw[1];
    let tx_id = raw[2];
    let body = if msg_len >= 3 { &raw[3..msg_len] } else { &[] };

    match command {
        cmd::BUTTON_PRESS if body.len() >= 2 => Some(DecodedPacket::Button {
            wire_id: body[0],
            pressed: body[1] == 0x00,
        }),
        cmd::KNOB_ROTATE if body.len() >= 2 => Some(DecodedPacket::KnobRotate {
            wire_id: body[0],
            delta: body[1] as i8,
        }),
        cmd::TOUCH if body.len() >= 6 => Some(DecodedPacket::Touch {
            ended: false,
            x: u16::from_be_bytes([body[1], body[2]]),
            y: u16::from_be_bytes([body[3], body[4]]),
            touch_id: body[5],
        }),
        cmd::TOUCH_END if body.len() >= 6 => Some(DecodedPacket::Touch {
            ended: true,
            x: u16::from_be_bytes([body[1], body[2]]),
            y: u16::from_be_bytes([body[3], body[4]]),
            touch_id: body[5],
        }),
        _ if tx_id != 0 => Some(DecodedPacket::Ack { command, tx_id }),
        _ => Some(DecodedPacket::Other { command, tx_id }),
    }
}

/// Tracks active touch IDs so first `TOUCH` emits `TouchDown` and subsequent ones emit `TouchMove`.
#[derive(Default)]
pub struct TouchTracker {
    active: HashMap<u8, (u16, u16, Option<KeyPos>)>,
}

impl TouchTracker {
    pub fn on_touch(&mut self, ended: bool, x: u16, y: u16, touch_id: u8) -> HardwareEvent {
        let key = KeyPos::hit_test(x, y);
        if ended {
            let prev_key = self.active.remove(&touch_id).and_then(|(_, _, k)| k);
            HardwareEvent::TouchUp {
                touch_id,
                x,
                y,
                key: key.or(prev_key),
            }
        } else {
            let is_new = self
                .active
                .insert(touch_id, (x, y, key))
                .is_none();
            if is_new {
                HardwareEvent::TouchDown {
                    touch_id,
                    x,
                    y,
                    key,
                }
            } else {
                HardwareEvent::TouchMove {
                    touch_id,
                    x,
                    y,
                    key,
                }
            }
        }
    }
}

struct AckState {
    last_tx: Mutex<u8>,
    cond: Condvar,
}

impl AckState {
    fn new() -> Self {
        Self {
            last_tx: Mutex::new(0),
            cond: Condvar::new(),
        }
    }

    fn notify(&self, tx_id: u8) {
        let mut guard = self.last_tx.lock().unwrap();
        *guard = tx_id;
        self.cond.notify_all();
    }

    fn wait_for(&self, tx_id: u8, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut guard = self.last_tx.lock().unwrap();
        while *guard != tx_id {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (next, res) = self.cond.wait_timeout(guard, remaining).unwrap();
            guard = next;
            if res.timed_out() {
                break;
            }
        }
    }
}

/// Handle to a background Loupedeck Live S connection manager with automatic reconnection.
pub struct LiveSHandle {
    cmd_tx: mpsc::UnboundedSender<HardwareCommand>,
    shutdown: Arc<AtomicBool>,
}

impl LiveSHandle {
    /// Spawns a background supervisor thread that discovers (or opens `explicit_port`), performs
    /// the WebSocket-over-serial handshake, streams hardware events to `event_tx`, and reconnects
    /// automatically if the USB cable is unplugged or Logi Options+ releases the port.
    pub fn spawn(
        explicit_port: Option<String>,
        event_tx: mpsc::UnboundedSender<HardwareEvent>,
    ) -> Self {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<HardwareCommand>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&shutdown);

        std::thread::Builder::new()
            .name("loupedeck-live-s".to_owned())
            .spawn(move || {
                let mut warned_missing = false;
                while !stop.load(Ordering::Relaxed) {
                    let port_path = match &explicit_port {
                        Some(p) => Some(p.clone()),
                        None => match discover_live_s() {
                            Ok(mut list) if !list.is_empty() => Some(list.remove(0).path),
                            Ok(_) => None,
                            Err(err) => {
                                tracing::warn!("serial port enumeration failed: {err}");
                                None
                            }
                        },
                    };

                    let Some(path) = port_path else {
                        if !warned_missing {
                            tracing::info!(
                                "waiting for Loupedeck Live S (VID 0x2EC2 / PID 0x0006)... \
                                 (tip: close Logi Options+ if it is holding the device)"
                            );
                            let all = list_usb_ports();
                            if !all.is_empty() {
                                tracing::debug!("visible serial ports: {all:?}");
                            }
                            warned_missing = true;
                        }
                        // Drain stale outbound commands while disconnected so memory stays flat.
                        while cmd_rx.try_recv().is_ok() {}
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    };

                    warned_missing = false;
                    match open_and_handshake(&path) {
                        Ok(port) => {
                            tracing::info!("connected to Loupedeck Live S on {path}");
                            let _ = event_tx.send(HardwareEvent::Connected { port: path.clone() });
                            let reason = run_session(port, &mut cmd_rx, &event_tx, &stop);
                            tracing::warn!("Loupedeck Live S disconnected ({path}): {reason}");
                            let _ = event_tx.send(HardwareEvent::Disconnected { reason });
                        }
                        Err(err) => {
                            tracing::warn!("could not open Loupedeck Live S on {path}: {err}");
                        }
                    }

                    if !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
            })
            .expect("spawn loupedeck-live-s thread");

        Self { cmd_tx, shutdown }
    }

    pub fn send(&self, cmd: HardwareCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

impl Drop for LiveSHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn open_and_handshake(path: &str) -> Result<Box<dyn SerialPort>, DriverError> {
    let mut port = serialport::new(path, BAUD_RATE)
        .timeout(Duration::from_millis(200))
        .open()?;

    // Clear any stale bytes before sending the upgrade request.
    let _ = port.clear(serialport::ClearBuffer::All);
    port.write_all(WS_UPGRADE_HEADER)?;
    port.flush()?;

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut response = Vec::with_capacity(256);
    let mut scratch = [0u8; 256];

    while Instant::now() < deadline {
        match port.read(&mut scratch) {
            Ok(0) => continue,
            Ok(n) => {
                response.extend_from_slice(&scratch[..n]);
                if response.windows(4).any(|w| w == b"\r\n\r\n")
                    || response.windows(2).any(|w| w == b"\n\n")
                {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::TimedOut => continue,
            Err(err) => return Err(DriverError::Io(err)),
        }
    }

    if !response.starts_with(WS_UPGRADE_RESPONSE) {
        let preview = String::from_utf8_lossy(&response);
        return Err(DriverError::Handshake(format!(
            "expected HTTP/1.1 upgrade response, got: {preview:?}"
        )));
    }

    port.set_timeout(Duration::from_millis(25))?;
    Ok(port)
}

fn run_session(
    mut writer: Box<dyn SerialPort>,
    cmd_rx: &mut mpsc::UnboundedReceiver<HardwareCommand>,
    event_tx: &mpsc::UnboundedSender<HardwareEvent>,
    global_stop: &Arc<AtomicBool>,
) -> String {
    let mut reader = match writer.try_clone() {
        Ok(clone) => clone,
        Err(err) => return format!("failed to clone serial port handle: {err}"),
    };

    let session_dead = Arc::new(AtomicBool::new(false));
    let reader_dead = Arc::clone(&session_dead);
    let reader_stop = Arc::clone(global_stop);
    let acks = Arc::new(AckState::new());
    let reader_acks = Arc::clone(&acks);
    let reader_events = event_tx.clone();

    let reader_thread = std::thread::Builder::new()
        .name("loupedeck-reader".to_owned())
        .spawn(move || {
            let mut parser = InboundParser::default();
            let mut touches = TouchTracker::default();
            let mut buf = [0u8; 1024];

            while !reader_stop.load(Ordering::Relaxed) && !reader_dead.load(Ordering::Relaxed) {
                match reader.read(&mut buf) {
                    Ok(0) => {}
                    Ok(n) => {
                        for frame in parser.push(&buf[..n]) {
                            let Some(packet) = decode_packet(&frame) else {
                                continue;
                            };
                            match packet {
                                DecodedPacket::Ack { tx_id, .. } => {
                                    reader_acks.notify(tx_id);
                                }
                                DecodedPacket::Button { wire_id, pressed } => {
                                    if let Some(button) = PhysicalButton::from_wire(wire_id) {
                                        let _ = reader_events
                                            .send(HardwareEvent::Button { button, pressed });
                                    } else if let Some(dial) = DialId::from_wire(wire_id) {
                                        let _ = reader_events
                                            .send(HardwareEvent::DialPress { dial, pressed });
                                    }
                                }
                                DecodedPacket::KnobRotate { wire_id, delta } => {
                                    if let Some(dial) = DialId::from_wire(wire_id) {
                                        let _ = reader_events
                                            .send(HardwareEvent::DialRotate { dial, delta });
                                    }
                                }
                                DecodedPacket::Touch {
                                    ended,
                                    x,
                                    y,
                                    touch_id,
                                } => {
                                    let ev = touches.on_touch(ended, x, y, touch_id);
                                    let _ = reader_events.send(ev);
                                }
                                DecodedPacket::Other { .. } => {}
                            }
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::TimedOut => {}
                    Err(err) => {
                        reader_dead.store(true, Ordering::Relaxed);
                        return format!("read error: {err}");
                    }
                }
            }
            "closed".to_owned()
        })
        .expect("spawn loupedeck-reader thread");

    let mut tx_id: u8 = 0;
    let mut next_tx = || -> u8 {
        tx_id = tx_id.wrapping_add(1);
        if tx_id == 0 {
            tx_id = 1;
        }
        tx_id
    };

    let mut disconnect_reason = "shutdown".to_owned();

    let mut send_packet = |writer: &mut Box<dyn SerialPort>,
                           command: u8,
                           payload: &[u8],
                           wait_ack: bool|
     -> io::Result<()> {
        let id = next_tx();
        let frame = frame_outbound(command, id, payload);
        writer.write_all(&frame)?;
        writer.flush()?;
        if wait_ack {
            acks.wait_for(id, Duration::from_millis(80));
        }
        Ok(())
    };

    while !global_stop.load(Ordering::Relaxed) && !session_dead.load(Ordering::Relaxed) {
        match cmd_rx.try_recv() {
            Ok(command) => {
                let res = match command {
                    HardwareCommand::DrawTile {
                        key,
                        rgb565,
                        refresh,
                    } => {
                        let (x, y) = key.tile_origin();
                        let payload =
                            build_framebuff_payload(x, y, TILE_SIZE, TILE_SIZE, &rgb565);
                        send_packet(&mut writer, cmd::FRAMEBUFF, &payload, true).and_then(|()| {
                            if refresh {
                                send_packet(&mut writer, cmd::DRAW, &DISPLAY_MAIN_ID, true)
                            } else {
                                Ok(())
                            }
                        })
                    }
                    HardwareCommand::ClearScreen => {
                        // Clear in 3 horizontal strips (480×90 = 86,400 bytes each) to keep each
                        // serial write well-bounded.
                        let black = vec![0u8; usize::from(SCREEN_WIDTH) * 90 * 2];
                        let mut result = Ok(());
                        for row in 0..3u16 {
                            let payload = build_framebuff_payload(
                                0,
                                row * 90,
                                SCREEN_WIDTH,
                                90,
                                &black,
                            );
                            result = send_packet(&mut writer, cmd::FRAMEBUFF, &payload, true);
                            if result.is_err() {
                                break;
                            }
                        }
                        result.and_then(|()| {
                            send_packet(&mut writer, cmd::DRAW, &DISPLAY_MAIN_ID, true)
                        })
                    }
                    HardwareCommand::Refresh => {
                        send_packet(&mut writer, cmd::DRAW, &DISPLAY_MAIN_ID, true)
                    }
                    HardwareCommand::SetButtonColor { button, color } => send_packet(
                        &mut writer,
                        cmd::SET_COLOR,
                        &[button.wire_id(), color.r, color.g, color.b],
                        false,
                    ),
                    HardwareCommand::SetBrightness(level) => send_packet(
                        &mut writer,
                        cmd::SET_BRIGHTNESS,
                        &[level.min(MAX_BRIGHTNESS)],
                        false,
                    ),
                    HardwareCommand::Vibrate(haptic) => {
                        send_packet(&mut writer, cmd::SET_VIBRATION, &[haptic as u8], false)
                    }
                };

                if let Err(err) = res {
                    disconnect_reason = format!("write error: {err}");
                    session_dead.store(true, Ordering::Relaxed);
                    break;
                }
            }
            Err(mpsc::error::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(4));
            }
            Err(mpsc::error::TryRecvError::Disconnected) => {
                disconnect_reason = "host command channel closed".to_owned();
                break;
            }
        }
    }

    let _ = writer.write_all(WS_CLOSE_FRAME);
    let _ = writer.flush();
    session_dead.store(true, Ordering::Relaxed);
    if let Ok(reader_reason) = reader_thread.join() {
        if disconnect_reason == "shutdown" && reader_reason != "closed" {
            disconnect_reason = reader_reason;
        }
    }
    disconnect_reason
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_frame_uses_6_byte_ws_header() {
        let frame = frame_outbound(cmd::SET_BRIGHTNESS, 1, &[8]);
        assert_eq!(frame.len(), 6 + 4);
        assert_eq!(&frame[..6], &[0x82, 0x84, 0, 0, 0, 0]);
        assert_eq!(&frame[6..], &[4, cmd::SET_BRIGHTNESS, 1, 8]);
    }

    #[test]
    fn large_frame_uses_14_byte_ws_header() {
        let payload = vec![0xAB; 12_810];
        let frame = frame_outbound(cmd::FRAMEBUFF, 7, &payload);
        assert_eq!(frame.len(), 14 + 12_813);
        assert_eq!(frame[0], 0x82);
        assert_eq!(frame[1], 0xff);
        assert_eq!(
            u32::from_be_bytes([frame[6], frame[7], frame[8], frame[9]]),
            12_813
        );
        assert_eq!(frame[14], 0xff);
        assert_eq!(frame[15], cmd::FRAMEBUFF);
        assert_eq!(frame[16], 7);
    }

    #[test]
    fn key_geometry_and_hit_testing_cover_5x3_grid() {
        let top_left = KeyPos::new(0, 0).unwrap();
        assert_eq!(top_left.tile_origin(), (18, 5));

        let bottom_right = KeyPos::new(4, 2).unwrap();
        assert_eq!(bottom_right.tile_origin(), (378, 185));

        // Left/right bezel deadzone returns None
        assert_eq!(KeyPos::hit_test(14, 100), None);
        assert_eq!(KeyPos::hit_test(465, 100), None);
        assert_eq!(KeyPos::hit_test(100, 270), None);

        // Center of every tile resolves back to itself
        for row in 0..GRID_ROWS {
            for col in 0..GRID_COLS {
                let pos = KeyPos::new(col, row).unwrap();
                let (x, y) = pos.tile_origin();
                assert_eq!(KeyPos::hit_test(x + 40, y + 40), Some(pos));
            }
        }
    }

    #[test]
    fn inbound_parser_handles_split_and_concatenated_frames() {
        let mut parser = InboundParser::default();
        // Two frames: button down on button 0 (0x07), knob top-left rotate +1
        let f1 = [0x82, 5, 5, cmd::BUTTON_PRESS, 0, wire_id::BUTTON_0, 0x00];
        let f2 = [0x82, 5, 5, cmd::KNOB_ROTATE, 0, wire_id::KNOB_TOP_LEFT, 0x01];

        let mut stream = Vec::new();
        stream.extend_from_slice(&[0x00, 0x11]); // leading noise ignored
        stream.extend_from_slice(&f1);
        stream.extend_from_slice(&f2);

        // Feed byte by byte
        let mut out = Vec::new();
        for chunk in stream.chunks(2) {
            out.extend(parser.push(chunk));
        }
        assert_eq!(out.len(), 2);
        assert_eq!(
            decode_packet(&out[0]),
            Some(DecodedPacket::Button {
                wire_id: wire_id::BUTTON_0,
                pressed: true
            })
        );
        assert_eq!(
            decode_packet(&out[1]),
            Some(DecodedPacket::KnobRotate {
                wire_id: wire_id::KNOB_TOP_LEFT,
                delta: 1
            })
        );
    }

    #[test]
    fn touch_tracker_transitions_down_move_up() {
        let mut tracker = TouchTracker::default();
        let down = tracker.on_touch(false, 60, 45, 3);
        assert_eq!(
            down,
            HardwareEvent::TouchDown {
                touch_id: 3,
                x: 60,
                y: 45,
                key: KeyPos::new(0, 0),
            }
        );
        let mv = tracker.on_touch(false, 62, 46, 3);
        assert_eq!(
            mv,
            HardwareEvent::TouchMove {
                touch_id: 3,
                x: 62,
                y: 46,
                key: KeyPos::new(0, 0),
            }
        );
        let up = tracker.on_touch(true, 62, 46, 3);
        assert_eq!(
            up,
            HardwareEvent::TouchUp {
                touch_id: 3,
                x: 62,
                y: 46,
                key: KeyPos::new(0, 0),
            }
        );
    }
}
