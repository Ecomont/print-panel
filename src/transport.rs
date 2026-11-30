use crate::core::{Intervention, Printer, Snapshot, State, clean, local_ip, orca_printers};
use anyhow::{Context, Result, bail};
use curl::easy::{Auth, Easy, List};
use openssl::{
    ssl::{SslConnector, SslMethod, SslStream},
    x509::{X509, store::X509StoreBuilder},
};
use serde_json::{Map, Value, json};
use std::{
    io::{self, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tungstenite::{
    Error as WsError, Message, WebSocket, protocol::WebSocketConfig, stream::MaybeTlsStream,
};

const MAX_REPORT: usize = 1_048_576;
const BAMBU_FIELDS: &[&str] = &[
    "gcode_state",
    "mc_percent",
    "mc_remaining_time",
    "subtask_name",
    "subtask_id",
    "layer_num",
    "total_layer_num",
    "nozzle_temper",
    "bed_temper",
    "print_error",
    "hms",
];

const REQUESTED_PAUSE: u32 = 0x03008013;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Network,
    Certificate,
    Credentials,
    Telemetry,
    Protocol,
}

impl Failure {
    pub fn message(self) -> &'static str {
        match self {
            Self::Network => "La impresora no responde en la red local.",
            Self::Certificate => "No se pudo verificar la identidad de la impresora.",
            Self::Credentials => "La impresora rechazó la credencial o sus permisos.",
            Self::Telemetry => "La impresora responde, pero no envía su estado.",
            Self::Protocol => "La impresora devolvió datos de estado no válidos.",
        }
    }
}

pub type TransportResult<T> = std::result::Result<T, Failure>;

fn number(value: &Value, maximum: f64) -> Option<f64> {
    let value = value.as_f64().or_else(|| value.as_str()?.parse().ok())?;
    (value.is_finite() && value >= 0. && value <= maximum).then_some(value)
}
fn integer(value: &Value, maximum: u64) -> Option<u64> {
    number(value, maximum as f64).map(|value| value as u64)
}
fn text(value: &Value) -> String {
    clean(value.as_str().unwrap_or_default(), 100)
}
fn job_id(value: &Value) -> String {
    let raw = value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_i64().map(|i| i.to_string()))
        .unwrap_or_default();
    if matches!(raw.as_str(), "0" | "-1") {
        String::new()
    } else {
        clean(&raw, 160)
    }
}

fn bambu_state(raw: &Value) -> Option<State> {
    Some(match raw.as_str()? {
        "IDLE" => State::Idle,
        "RUNNING" => State::Printing,
        "PREPARE" | "INIT" | "SLICING" => State::Preparing,
        "PAUSE" | "PAUSED" => State::Paused,
        "FINISH" => State::Done,
        "FAILED" => State::Error,
        "CANCEL" | "CANCELED" | "CANCELLED" | "STOPPED" => State::Cancelled,
        _ => return None,
    })
}

// The identifiers below are documented in Bambu Studio's resources/hms/hms_en_093.json.
fn print_reason(code: u32) -> Option<&'static str> {
    Some(match code {
        0x07008011 => "Falta filamento",
        0x03008007 => "Corte de corriente",
        0x03008008 => "Temperatura de boquilla",
        0x03008009 => "Temperatura de cama",
        0x0300800E => "Archivo no disponible",
        0x0300800F => "Puerta abierta",
        REQUESTED_PAUSE => "Pausa solicitada",
        _ => return None,
    })
}

fn hms_reason(attr: u32, code: u32) -> Option<&'static str> {
    if matches!(
        (attr, code),
        (0x07FF2000, 0x00020001) | (0x07007000, 0x00020007)
    ) {
        return Some("Falta filamento");
    }
    let module = attr >> 16;
    let slot = attr & 0xffff;
    if !matches!(module, 0x0700..=0x0703 | 0x1200..=0x1203)
        || !matches!(slot, 0x2000 | 0x2100 | 0x2200 | 0x2300)
    {
        return None;
    }
    match code {
        0x00020001 => Some("Falta filamento"),
        0x00020004 => Some("Posible filamento roto"),
        _ => None,
    }
}

fn bambu_intervention(report: &Value, error: u32) -> Option<Intervention> {
    let mut codes = Vec::new();
    let mut reason = print_reason(error);
    if error != 0 {
        codes.push(format!("{:04X}-{:04X}", error >> 16, error & 0xffff));
    }
    if let Some(hms) = report["hms"].as_array() {
        for entry in hms.iter().take(32) {
            let (Some(attr), Some(code)) = (
                integer(&entry["attr"], u32::MAX.into()).map(|n| n as u32),
                integer(&entry["code"], u32::MAX.into()).map(|n| n as u32),
            ) else {
                continue;
            };
            if attr == 0 || !matches!(code >> 16, 1 | 2) {
                continue;
            }
            if reason.is_none() && error != REQUESTED_PAUSE {
                reason = hms_reason(attr, code);
            }
            let formatted = format!(
                "{:04X}-{:04X}-{:04X}-{:04X}",
                attr >> 16,
                attr & 0xffff,
                code >> 16,
                code & 0xffff
            );
            if !codes.contains(&formatted) && codes.len() < 8 {
                codes.push(formatted);
            }
        }
    }
    (!codes.is_empty()).then_some(Intervention { reason, codes })
}

pub fn from_bambu(report: &Value) -> Option<Snapshot> {
    let mut state = bambu_state(&report["gcode_state"])?;
    let error = integer(&report["print_error"], u32::MAX.into()).unwrap_or_default() as u32;
    let intervention = state
        .waiting()
        .then(|| bambu_intervention(report, error))
        .flatten();
    if state == State::Paused
        && (error != 0 && error != REQUESTED_PAUSE
            || error == 0
                && intervention
                    .as_ref()
                    .is_some_and(|alert| alert.reason.is_some()))
    {
        state = State::Error;
    }
    Some(Snapshot {
        state,
        progress: number(&report["mc_percent"], 100.),
        remaining: integer(&report["mc_remaining_time"], 43_200).map(|m| m * 60),
        job: text(&report["subtask_name"]),
        job_id: job_id(&report["subtask_id"]),
        layer: integer(&report["layer_num"], 2_592_000),
        layers: integer(&report["total_layer_num"], 2_592_000),
        nozzle: number(&report["nozzle_temper"], 500.),
        bed: number(&report["bed_temper"], 250.),
        intervention,
        ..Snapshot::default()
    })
}

fn merge_bambu(report: &mut Value, update: &Value) -> bool {
    let Some(update) = update.as_object() else {
        return false;
    };
    if update
        .get("command")
        .is_some_and(|value| !value.is_null() && value != "push_status")
    {
        return false;
    }
    let mut delta: Map<_, _> = BAMBU_FIELDS
        .iter()
        .filter_map(|&field| update.get(field).map(|value| (field.into(), value.clone())))
        .collect();
    let old_state = bambu_state(&report["gcode_state"]);
    let new_state = delta.get("gcode_state").and_then(bambu_state);
    if new_state.is_none() {
        delta.remove("gcode_state");
    }
    let old_job = job_id(&report["subtask_id"]);
    let new_job = delta.get("subtask_id").map(job_id).unwrap_or_default();
    let report = report.as_object_mut().expect("Bambu report object");
    if let (Some(old), Some(new)) = (old_state, new_state)
        && old.waiting() != new.waiting()
    {
        report.remove("print_error");
        report.remove("hms");
    }
    if new_state.is_some_and(State::active) && old_state.is_some_and(|s| !s.active())
        || !old_job.is_empty() && !new_job.is_empty() && old_job != new_job
    {
        report.retain(|field, _| {
            matches!(
                field.as_str(),
                "nozzle_temper" | "bed_temper" | "gcode_state"
            )
        });
    }
    let changed = !delta.is_empty();
    report.extend(delta);
    changed
}

pub fn from_moonraker(response: &Value) -> TransportResult<Snapshot> {
    let report = &response["result"]["status"];
    let job = &report["print_stats"];
    let state = match job["state"].as_str() {
        Some("standby") => State::Idle,
        Some("printing") => State::Printing,
        Some("paused") => State::Paused,
        Some("complete") => State::Done,
        Some("error") => State::Error,
        Some("cancelled") => State::Cancelled,
        _ => return Err(Failure::Telemetry),
    };
    let progress = number(&report["display_status"]["progress"], 1.)
        .or_else(|| number(&report["virtual_sdcard"]["progress"], 1.));
    Ok(Snapshot {
        state,
        progress: progress.map(|v| v * 100.),
        remaining: integer(&report["display_status"]["time_remaining"], 2_592_000),
        job: text(&job["filename"]),
        layer: integer(&job["info"]["current_layer"], 2_592_000),
        layers: integer(&job["info"]["total_layer"], 2_592_000),
        nozzle: number(&report["extruder"]["temperature"], 500.),
        bed: number(&report["heater_bed"]["temperature"], 250.),
        detail: text(&job["message"]),
        ..Snapshot::default()
    })
}

fn from_prusa(status: &Value, details: &Value) -> TransportResult<Snapshot> {
    let printer = &status["printer"];
    let job = &status["job"];
    let state = match printer["state"].as_str() {
        Some("IDLE" | "READY") => State::Idle,
        Some("PRINTING") => State::Printing,
        Some("PAUSED") => State::Paused,
        Some("FINISHED") => State::Done,
        Some("STOPPED") => State::Cancelled,
        Some("ERROR" | "ATTENTION") => State::Error,
        _ => return Err(Failure::Telemetry),
    };
    let file = &details["file"];
    Ok(Snapshot {
        state,
        progress: number(&job["progress"], 100.),
        remaining: integer(&job["time_remaining"], 2_592_000),
        job: text(if file["display_name"].is_string() {
            &file["display_name"]
        } else {
            &file["name"]
        }),
        job_id: job_id(if job["id"].is_null() {
            &details["id"]
        } else {
            &job["id"]
        }),
        nozzle: number(&printer["temp_nozzle"], 500.),
        bed: number(&printer["temp_bed"], 250.),
        ..Snapshot::default()
    })
}

fn from_octo(response: &Value) -> TransportResult<Snapshot> {
    let description = response["state"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let state = match description.split(':').next().unwrap_or_default() {
        "operational" => State::Idle,
        "printing" | "finishing" | "resuming" | "cancelling" => State::Printing,
        "starting" => State::Preparing,
        "paused" | "pausing" => State::Paused,
        "error" => State::Error,
        "closed" | "offline" => State::Offline,
        "connecting" => State::Connecting,
        _ => return Err(Failure::Telemetry),
    };
    let progress = &response["progress"];
    let file = &response["job"]["file"];
    Ok(Snapshot {
        state,
        progress: number(&progress["completion"], 100.),
        remaining: integer(&progress["printTimeLeft"], 2_592_000),
        job: text(if file["display"].is_string() {
            &file["display"]
        } else {
            &file["name"]
        }),
        detail: text(&response["error"]),
        ..Snapshot::default()
    })
}

fn octo_messages(message: &str) -> Vec<Value> {
    if message.starts_with("a[") {
        let messages: Vec<String> = serde_json::from_str(&message[1..]).unwrap_or_default();
        messages
            .into_iter()
            .filter_map(|msg| serde_json::from_str(&msg).ok())
            .collect()
    } else if message.starts_with('{') {
        serde_json::from_str(message).into_iter().collect()
    } else {
        Vec::new()
    }
}
fn octo_event(value: &Value) -> Option<Snapshot> {
    let event = &value["event"];
    let state = match event["type"].as_str()? {
        "PrintDone" => State::Done,
        "PrintFailed" => State::Error,
        "PrintCancelled" => State::Cancelled,
        _ => return None,
    };
    let payload = &event["payload"];
    Some(Snapshot {
        state,
        job: text(if payload["name"].is_string() {
            &payload["name"]
        } else {
            &payload["path"]
        }),
        progress: (state == State::Done).then_some(100.),
        detail: text(&payload["reason"]),
        explicit_event: true,
        ..Snapshot::default()
    })
}

static BAMBU_TLS: OnceLock<Result<SslConnector>> = OnceLock::new();

fn bambu_tls() -> Result<SslConnector> {
    let mut roots = X509StoreBuilder::new()?;
    for certificate in X509::stack_from_pem(include_bytes!("../assets/bambu-ca.pem"))? {
        roots.add_cert(certificate)?;
    }
    let mut builder = SslConnector::builder(SslMethod::tls_client())?;
    builder.set_cert_store(roots.build());
    Ok(builder.build())
}

pub fn bambu_socket(
    printer: &Printer,
    port: u16,
    timeout: Duration,
) -> TransportResult<SslStream<TcpStream>> {
    let ip: IpAddr = printer.endpoint.parse().map_err(|_| Failure::Protocol)?;
    if !local_ip(ip) {
        return Err(Failure::Protocol);
    }
    let stream = TcpStream::connect_timeout(&SocketAddr::new(ip, port), timeout)
        .map_err(|_| Failure::Network)?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|_| Failure::Network)?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|_| Failure::Network)?;
    let tls = BAMBU_TLS
        .get_or_init(bambu_tls)
        .as_ref()
        .map_err(|_| Failure::Certificate)?;
    tls.connect(&printer.serial, stream)
        .map_err(|error| match error {
            openssl::ssl::HandshakeError::Failure(ref stream)
                if stream.ssl().verify_result() != openssl::x509::X509VerifyResult::OK =>
            {
                Failure::Certificate
            }
            _ => Failure::Network,
        })
}

pub fn resolve(printer: &Printer, discovered: Option<IpAddr>) -> (Printer, String) {
    let mut target = printer.clone();
    let mut secret = String::new();
    if printer.follow_orca
        && let Some(found) = orca_printers()
            .into_iter()
            .find(|row| row.printer.serial == printer.serial)
    {
        target.endpoint = found.printer.endpoint;
        secret = found.code;
    }
    if let Some(address) = discovered {
        target.endpoint = address.to_string();
    }
    if secret.is_empty() {
        secret = crate::secret::lookup(&printer.id).unwrap_or_default();
    }
    (target, secret)
}

pub fn temporary_io(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

fn mqtt_field(out: &mut Vec<u8>, value: &str) -> TransportResult<()> {
    let len = u16::try_from(value.len()).map_err(|_| Failure::Protocol)?;
    out.extend(len.to_be_bytes());
    out.extend(value.as_bytes());
    Ok(())
}

fn mqtt_packet(stream: &mut impl Write, kind: u8, body: &[u8]) -> TransportResult<()> {
    let mut length = body.len();
    let mut header = vec![kind];
    loop {
        let digit = (length % 128) as u8;
        length /= 128;
        header.push(digit | if length != 0 { 0x80 } else { 0 });
        if length == 0 {
            break;
        }
    }
    stream
        .write_all(&header)
        .and_then(|_| stream.write_all(body))
        .map_err(|_| Failure::Network)
}

fn mqtt_decode(buffer: &[u8]) -> TransportResult<Option<(usize, u8, &[u8])>> {
    let Some(&header) = buffer.first() else {
        return Ok(None);
    };
    let mut length = 0usize;
    for i in 0..4 {
        let Some(&digit) = buffer.get(i + 1) else {
            return Ok(None);
        };
        length |= usize::from(digit & 127) << (i * 7);
        if length > MAX_REPORT {
            return Err(Failure::Protocol);
        }
        if digit & 128 == 0 {
            let start = i + 2;
            return Ok(buffer
                .get(start..start + length)
                .map(|payload| (start + length, header, payload)));
        }
    }
    Err(Failure::Protocol)
}

fn mqtt_read(
    stream: &mut impl Read,
    buffer: &mut Vec<u8>,
) -> TransportResult<Option<(u8, Vec<u8>)>> {
    loop {
        if let Some((used, kind, payload)) = mqtt_decode(buffer)? {
            let packet = (kind, payload.to_vec());
            buffer.drain(..used);
            return Ok(Some(packet));
        }
        let mut data = [0; 16384];
        match stream.read(&mut data) {
            Ok(0) => return Err(Failure::Network),
            Ok(n) => buffer.extend_from_slice(&data[..n]),
            Err(error) if temporary_io(&error) => return Ok(None),
            Err(_) => return Err(Failure::Network),
        }
    }
}

fn request_status(stream: &mut impl Write, topic: &str, sequence: u32) -> TransportResult<()> {
    let mut body = Vec::new();
    mqtt_field(&mut body, topic)?;
    body.extend(
        json!({"pushing":{"command":"pushall","sequence_id":sequence.to_string()}})
            .to_string()
            .as_bytes(),
    );
    mqtt_packet(stream, 0x30, &body)
}

fn bambu_watch(
    printer: &Printer,
    password: &str,
    stop: &AtomicBool,
    probe: bool,
    mut publish: impl FnMut(Snapshot),
) -> TransportResult<()> {
    if password.is_empty() {
        return Err(Failure::Credentials);
    }
    let mut stream = bambu_socket(printer, 8883, Duration::from_secs(4))?;
    stream
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(750)))
        .map_err(|_| Failure::Network)?;
    let start = Instant::now();
    let mut last_report = None;
    let mut next_full = start;
    let mut last_ping = start;
    let mut ping_pending = false;
    let mut subscribed = false;
    let mut sequence = 0;
    let mut buffer = Vec::new();
    let mut report = json!({});
    let topic = format!("device/{}/report", printer.serial);
    let request = format!("device/{}/request", printer.serial);
    let mut connect = Vec::new();
    mqtt_field(&mut connect, "MQTT")?;
    connect.extend([4, 0xc2, 0, 30]);
    mqtt_field(
        &mut connect,
        &format!("pp{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
    )?;
    mqtt_field(&mut connect, "bblp")?;
    mqtt_field(&mut connect, password)?;
    mqtt_packet(&mut stream, 0x10, &connect)?;
    connect.fill(0);
    while !stop.load(Ordering::Relaxed) {
        if let Some((kind, body)) = mqtt_read(&mut stream, &mut buffer)? {
            match kind >> 4 {
                2 if body.len() == 2 => {
                    if body[1] != 0 {
                        return Err(Failure::Credentials);
                    }
                    let mut subscribe = vec![0, 1];
                    mqtt_field(&mut subscribe, &topic)?;
                    subscribe.push(0);
                    mqtt_packet(&mut stream, 0x82, &subscribe)?;
                }
                9 if body.len() >= 3 => {
                    if body[2] >= 0x80 {
                        return Err(Failure::Credentials);
                    }
                    subscribed = true;
                }
                3 if subscribed && body.len() >= 2 => {
                    let end = 2 + u16::from_be_bytes([body[0], body[1]]) as usize;
                    if body.get(2..end) == Some(topic.as_bytes())
                        && kind & 0x06 == 0
                        && let Ok(value) = serde_json::from_slice::<Value>(&body[end..])
                        && merge_bambu(&mut report, &value["print"])
                        && let Some(snapshot) = from_bambu(&report)
                    {
                        last_report = Some(Instant::now());
                        publish(snapshot);
                        if probe {
                            return Ok(());
                        }
                    }
                }
                13 => ping_pending = false,
                _ => {}
            }
        }
        let now = Instant::now();
        if now.duration_since(last_report.unwrap_or(start))
            > Duration::from_secs(if last_report.is_some() { 120 } else { 13 })
        {
            return Err(Failure::Telemetry);
        }
        if subscribed && now >= next_full {
            sequence += 1;
            request_status(&mut stream, &request, sequence)?;
            next_full = now + Duration::from_secs(55);
        }
        if now.duration_since(last_ping) >= Duration::from_secs(20) {
            if ping_pending {
                return Err(Failure::Network);
            }
            mqtt_packet(&mut stream, 0xc0, &[])?;
            last_ping = now;
            ping_pending = true;
        }
    }
    let _ = mqtt_packet(&mut stream, 0xe0, &[]);
    Ok(())
}

pub fn local_http(url: &str) -> Result<Easy> {
    let mut easy = Easy::new();
    easy.url(url)?;
    easy.proxy("")?;
    easy.follow_location(false)?;
    easy.connect_timeout(Duration::from_secs(4))?;
    Ok(easy)
}

fn curl_failure(error: curl::Error) -> Failure {
    if matches!(error.code(), 51 | 58 | 60 | 77 | 83 | 90 | 91) {
        Failure::Certificate
    } else if error.is_write_error() {
        Failure::Protocol
    } else {
        Failure::Network
    }
}

struct Http<'a> {
    printer: &'a Printer,
    password: &'a str,
    details: Value,
    job_id: String,
}
type OctoSocket = WebSocket<MaybeTlsStream<TcpStream>>;

impl<'a> Http<'a> {
    fn request(&self, path: &str, body: Option<Value>, optional: bool) -> TransportResult<Value> {
        let mut easy = local_http(&format!("{}{path}", self.printer.endpoint))
            .map_err(|_| Failure::Protocol)?;
        easy.timeout(Duration::from_secs(7)).map_err(curl_failure)?;
        let mut headers = List::new();
        if !self.password.is_empty() {
            if self.printer.connector == "prusalink" && !self.printer.username.is_empty() {
                let mut auth = Auth::new();
                auth.digest(true);
                easy.http_auth(&auth).map_err(curl_failure)?;
                easy.username(&self.printer.username)
                    .map_err(curl_failure)?;
                easy.password(self.password).map_err(curl_failure)?;
            } else {
                if self.password.contains(['\r', '\n']) {
                    return Err(Failure::Credentials);
                }
                headers
                    .append(&format!("X-Api-Key: {}", self.password))
                    .map_err(curl_failure)?;
            }
        }
        if let Some(body) = body {
            headers
                .append("Content-Type: application/json")
                .map_err(curl_failure)?;
            easy.post(true).map_err(curl_failure)?;
            easy.post_fields_copy(body.to_string().as_bytes())
                .map_err(curl_failure)?;
        }
        easy.http_headers(headers).map_err(curl_failure)?;
        let mut data = Vec::new();
        {
            let mut transfer = easy.transfer();
            transfer
                .write_function(|chunk| {
                    if data.len() + chunk.len() > MAX_REPORT {
                        return Ok(0);
                    }
                    data.extend_from_slice(chunk);
                    Ok(chunk.len())
                })
                .map_err(curl_failure)?;
            transfer.perform().map_err(curl_failure)?;
        }
        match easy.response_code().map_err(curl_failure)? {
            204 => return Ok(json!({})),
            404 if optional => return Ok(json!({})),
            401 | 403 => return Err(Failure::Credentials),
            200 => {}
            _ => return Err(Failure::Protocol),
        }
        let data: Value = serde_json::from_slice(&data).map_err(|_| Failure::Protocol)?;
        if data.is_object() {
            Ok(data)
        } else {
            Err(Failure::Protocol)
        }
    }

    fn snapshot(&mut self) -> TransportResult<Snapshot> {
        match self.printer.connector.as_str() {
            "moonraker" => from_moonraker(&self.request("/printer/objects/query?print_stats&display_status&virtual_sdcard&extruder&heater_bed", None, false)?),
            "prusalink" => {
                let status = self.request("/api/v1/status", None, false)?;
                let stamp = job_id(&status["job"]["id"]);
                if stamp != self.job_id {
                    self.details = if stamp.is_empty() { Value::Null } else { self.request("/api/v1/job", None, true)? };
                    self.job_id = stamp;
                }
                from_prusa(&status, &self.details)
            }
            "octoprint" => from_octo(&self.request("/api/job", None, false)?),
            _ => Err(Failure::Protocol),
        }
    }

    fn octo_socket(&self) -> Result<OctoSocket> {
        let response = self
            .request("/api/login", Some(json!({"passive": true})), false)
            .map_err(|_| anyhow::anyhow!("sesión"))?;
        let user = response["name"]
            .as_str()
            .or_else(|| response["id"].as_str())
            .context("sesión")?;
        let token = response["session"].as_str().context("sesión")?;
        let address = crate::core::local_url(&self.printer.endpoint, false)?;
        let ip: IpAddr = address
            .host_str()
            .context("IP local")?
            .trim_matches(['[', ']'])
            .parse()?;
        let stream = TcpStream::connect_timeout(
            &SocketAddr::new(ip, address.port_or_known_default().context("puerto")?),
            Duration::from_secs(4),
        )?;
        stream.set_read_timeout(Some(Duration::from_secs(4)))?;
        stream.set_write_timeout(Some(Duration::from_secs(4)))?;
        let endpoint = format!("ws{}/sockjs/websocket", &self.printer.endpoint[4..]);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_REPORT))
            .max_frame_size(Some(MAX_REPORT));
        let (mut socket, _) =
            tungstenite::client_tls_with_config(endpoint.as_str(), stream, Some(config), None)
                .map_err(|_| anyhow::anyhow!("eventos"))?;
        let connection = match socket.get_mut() {
            MaybeTlsStream::Plain(stream) => stream,
            MaybeTlsStream::NativeTls(stream) => stream.get_mut(),
            _ => bail!("conexión no reconocida"),
        };
        connection.set_read_timeout(Some(Duration::from_millis(500)))?;
        socket.send(Message::text(
            json!({"auth":format!("{user}:{token}")}).to_string(),
        ))?;
        socket.send(Message::text(
            json!({"subscribe":{"state":false,"events":true,"plugins":false}}).to_string(),
        ))?;
        Ok(socket)
    }
}

fn pause(stop: &AtomicBool, duration: Duration) {
    let deadline = Instant::now() + duration;
    while !stop.load(Ordering::Relaxed)
        && let Some(wait) = deadline.checked_duration_since(Instant::now())
    {
        std::thread::park_timeout(wait.min(Duration::from_secs(1)));
    }
}

fn http_watch(
    printer: &Printer,
    password: &str,
    stop: &AtomicBool,
    probe: bool,
    mut publish: impl FnMut(Snapshot),
) -> TransportResult<()> {
    let mut api = Http {
        printer,
        password,
        details: Value::Null,
        job_id: String::new(),
    };
    let mut socket = None;
    let mut next_socket = Instant::now();
    let mut next_poll = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= next_poll {
            let snapshot = api.snapshot()?;
            next_poll = now + Duration::from_secs(if snapshot.state.active() { 4 } else { 12 });
            publish(snapshot);
            if probe {
                return Ok(());
            }
        }
        if printer.connector != "octoprint" {
            pause(stop, next_poll.saturating_duration_since(Instant::now()));
            continue;
        }
        if socket.is_none() && now >= next_socket {
            next_socket = now + Duration::from_secs(45);
            socket = api.octo_socket().ok();
        }
        match socket.as_mut().map(WebSocket::read) {
            Some(Ok(Message::Text(message))) => {
                for event in octo_messages(&message) {
                    if let Some(snapshot) = octo_event(&event) {
                        publish(snapshot);
                    }
                    if event.get("reauthRequired").is_some() {
                        socket = None;
                        next_socket = Instant::now();
                        break;
                    }
                }
            }
            Some(Err(WsError::Io(error))) if temporary_io(&error) => {}
            Some(Ok(Message::Close(_)) | Err(_)) => socket = None,
            Some(Ok(_)) => {}
            None => pause(
                stop,
                next_poll
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(2)),
            ),
        }
    }
    Ok(())
}

pub fn monitor(
    printer: &Printer,
    password: &str,
    stop: &AtomicBool,
    probe: bool,
    publish: impl FnMut(Snapshot),
) -> TransportResult<()> {
    if printer.connector == "bambu" {
        bambu_watch(printer, password, stop, probe, publish)
    } else {
        http_watch(printer, password, stop, probe, publish)
    }
}

pub fn test(printer: &Printer, password: &str) -> TransportResult<Snapshot> {
    let mut result = None;
    monitor(
        printer,
        password,
        &AtomicBool::new(false),
        true,
        |snapshot| result = Some(snapshot),
    )?;
    result.ok_or(Failure::Telemetry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        thread,
    };

    #[test]
    fn all_connectors_report_the_same_completion_state() {
        let bambu = from_bambu(&json!({"gcode_state":"FINISH", "mc_percent":100})).unwrap();
        let moonraker =
            from_moonraker(&json!({"result":{"status":{"print_stats":{"state":"complete"}}}}))
                .unwrap();
        let octoprint = octo_event(&json!({"event":{"type":"PrintDone"}})).unwrap();
        let prusalink = from_prusa(&json!({"printer":{"state":"FINISHED"}}), &json!({})).unwrap();
        assert_eq!(
            [
                bambu.state,
                moonraker.state,
                octoprint.state,
                prusalink.state
            ],
            [State::Done; 4]
        );
    }

    #[test]
    fn filament_runout_exposes_its_reason_and_both_raw_codes() {
        let reading = from_bambu(&json!({"gcode_state":"PAUSE", "print_error":0x07008011,
            "hms":[{"attr":0x12002000, "code":0x00020001}]}))
        .unwrap();
        assert_eq!(reading.state, State::Error);
        let alert = reading.intervention.unwrap();
        assert_eq!(alert.reason, Some("Falta filamento"));
        assert_eq!(alert.codes, ["0700-8011", "1200-2000-0002-0001"]);
    }

    #[test]
    fn unknown_codes_remain_visible_and_stale_or_informational_hms_stay_out_of_the_bar() {
        let unknown =
            from_bambu(&json!({"gcode_state":"FAILED", "print_error":0x0300eeee})).unwrap();
        let alert = unknown.intervention.unwrap();
        assert_eq!(alert.reason, None);
        assert_eq!(alert.codes, ["0300-EEEE"]);
        let reading = from_bambu(
            &json!({"gcode_state":"PAUSE", "hms":[{"attr":0x07002000, "code":0x00030001}]}),
        )
        .unwrap();
        assert_eq!(reading.state, State::Paused);
        assert!(reading.intervention.is_none());

        let mut cached = json!({"gcode_state":"PAUSE", "print_error":0x07008011,
            "hms":[{"attr":0x12002000,"code":0x00020001}]});
        merge_bambu(&mut cached, &json!({"gcode_state":"RUNNING"}));
        assert!(from_bambu(&cached).unwrap().intervention.is_none());
        merge_bambu(
            &mut cached,
            &json!({"gcode_state":"PAUSE","print_error":REQUESTED_PAUSE}),
        );
        let manual = from_bambu(&cached).unwrap();
        assert_eq!(manual.state, State::Paused);
        assert_eq!(
            manual.intervention.unwrap().reason,
            Some("Pausa solicitada")
        );
    }

    #[test]
    fn mqtt_length_is_incremental_and_bounded() {
        let mut encoded = Vec::new();
        mqtt_packet(&mut encoded, 0x30, &[b'a'; 300]).unwrap();
        assert!(mqtt_decode(&encoded[..3]).unwrap().is_none());
        let (used, kind, data) = mqtt_decode(&encoded).unwrap().unwrap();
        assert_eq!((used, kind, data.len()), (encoded.len(), 0x30, 300));
        assert!(mqtt_decode(&[0x30, 0xff, 0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn bambu_status_merges_and_preserves_pause() {
        let mut report = json!({});
        assert!(merge_bambu(
            &mut report,
            &json!({"gcode_state":"RUNNING", "mc_percent":68, "subtask_id":"one"})
        ));
        assert!(merge_bambu(
            &mut report,
            &json!({"gcode_state":"PAUSE", "print_error":0x03008013, "mc_remaining_time":14})
        ));
        let pause = from_bambu(&report).unwrap();
        assert_eq!(
            (pause.state, pause.progress, pause.remaining),
            (State::Paused, Some(68.), Some(840))
        );
        merge_bambu(
            &mut report,
            &json!({"gcode_state":"RUNNING", "subtask_id":"two"}),
        );
        assert_eq!(from_bambu(&report).unwrap().progress, None);
    }

    #[test]
    fn octoprint_sockjs_completion_is_explicit() {
        let message = format!(
            "a{}",
            json!([
                json!({"event":{"type":"PrintDone", "payload":{"name":"example"}}}).to_string()
            ])
        );
        let event = octo_event(&octo_messages(&message)[0]).unwrap();
        assert_eq!(event.state, State::Done);
        assert!(event.explicit_event);
    }

    #[test]
    fn polls_three_http_connectors_without_sending_credentials_to_other_hosts() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut read = BufReader::new(&stream);
                let mut request = String::new();
                let mut headers = String::new();
                read.read_line(&mut request).unwrap();
                loop {
                    let mut line = String::new();
                    if read.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    headers.push_str(&line);
                }
                assert!(headers.to_ascii_lowercase().contains("x-api-key: fixture"));
                let response = match request.split_whitespace().nth(1).unwrap() {
                    "/printer/objects/query?print_stats&display_status&virtual_sdcard&extruder&heater_bed" =>
                        json!({"result":{"status":{"print_stats":{"state":"printing","filename":"fixture"},"display_status":{"progress":0.5}}}}),
                    "/api/v1/status" => json!({"printer":{"state":"PRINTING"},"job":{"id":31,"progress":42}}),
                    "/api/v1/job" => json!({"file":{"display_name":"fixture"}}),
                    "/api/job" => json!({"state":"Printing","progress":{"completion":20},"job":{"file":{"name":"fixture"}}}),
                    other => panic!("unexpected route {other}"),
                }.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                    response.len(),
                    response
                )
                .unwrap();
            }
        });
        for (connector, model, progress) in [
            ("moonraker", "voron-24", 50.),
            ("prusalink", "prusa-mini", 42.),
            ("octoprint", "generic-open", 20.),
        ] {
            let printer = Printer {
                connector: connector.into(),
                model: model.into(),
                endpoint: format!("http://{host}"),
                ..Printer::default()
            }
            .validate()
            .unwrap();
            let snapshot = test(&printer, "fixture").unwrap();
            assert_eq!(
                (snapshot.state, snapshot.progress, snapshot.job.as_str()),
                (State::Printing, Some(progress), "fixture")
            );
        }
        server.join().unwrap();
    }
}
