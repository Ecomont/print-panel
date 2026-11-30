use anyhow::{Context, Result, ensure};
use chrono::Local;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env,
    fs::{self, DirBuilder, File},
    io::Write,
    net::IpAddr,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::LazyLock,
};
use url::{Host, Url};

#[derive(Clone, Debug, Deserialize)]
pub struct Model {
    pub name: String,
    pub short: String,
    pub silhouette: String,
    pub sources: Vec<String>,
}

#[derive(Deserialize)]
pub struct Catalog {
    pub models: BTreeMap<String, Model>,
    pub order: Vec<String>,
    pub bambu_codes: BTreeMap<String, String>,
    pub connectors: BTreeMap<String, String>,
    pub drawings: BTreeMap<String, [String; 2]>,
}

pub static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../assets/models.json"))
        .expect("valid bundled model catalogue")
});

pub fn clean(value: &str, limit: usize) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

pub fn local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
    }
}

pub fn local_url(input: &str, camera: bool) -> Result<Url> {
    let parsed = Url::parse(input).context("Introduce una URL HTTP(S) con IP local.")?;
    let local = match parsed.host() {
        Some(Host::Ipv4(ip)) => local_ip(ip.into()),
        Some(Host::Ipv6(ip)) => local_ip(ip.into()),
        _ => false,
    };
    ensure!(
        local
            && matches!(parsed.scheme(), "http" | "https")
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.fragment().is_none()
            && (camera || parsed.query().is_none()),
        "Usa una URL HTTP(S) con IP local y sin credenciales en la dirección."
    );
    Ok(parsed)
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Printer {
    pub id: String,
    pub name: String,
    pub connector: String,
    pub model: String,
    pub endpoint: String,
    pub serial: String,
    pub username: String,
    pub follow_orca: bool,
    pub camera_url: String,
}

impl Printer {
    pub fn validate(mut self) -> Result<Self> {
        let model = CATALOG
            .models
            .get(&self.model)
            .context("Elige un modelo de impresora.")?;
        ensure!(
            model.sources.contains(&self.connector),
            "Elige una conexión compatible con el modelo."
        );
        if self.id.is_empty() {
            self.id = uuid::Uuid::new_v4().simple().to_string();
        }
        ensure!(
            self.id.len() == 32 && self.id.bytes().all(|b| b.is_ascii_hexdigit()),
            "La impresora tiene un identificador incorrecto."
        );
        self.name = clean(&self.name, 42);
        if self.name.is_empty() {
            self.name.clone_from(&model.short);
        }
        self.endpoint = self.endpoint.trim().into();
        self.username = clean(&self.username, 100);
        if self.connector == "bambu" {
            self.serial = self.serial.trim().to_ascii_uppercase();
            ensure!(
                valid_serial(&self.serial),
                "Introduce el número de serie de Bambu."
            );
            let ip = self
                .endpoint
                .parse::<IpAddr>()
                .context("Introduce una IP local.")?;
            ensure!(local_ip(ip), "Introduce una IP privada o local.");
            self.endpoint = ip.to_string();
        } else {
            self.serial.clear();
            self.follow_orca = false;
            if !self.endpoint.contains("://") {
                self.endpoint = format!("http://{}", self.endpoint);
            }
            let mut url = local_url(&self.endpoint, false)?;
            if self.connector == "moonraker"
                && url.scheme() == "http"
                && url.port().is_none()
                && url.path() == "/"
            {
                url.set_port(Some(7125))
                    .map_err(|_| anyhow::anyhow!("Puerto incorrecto."))?;
            }
            self.endpoint = url.as_str().trim_end_matches('/').into();
        }
        self.camera_url = if self.camera_url.trim().is_empty() {
            String::new()
        } else {
            local_url(self.camera_url.trim(), true)?.into()
        };
        Ok(self)
    }

    pub fn has_camera(&self) -> bool {
        !self.camera_url.is_empty() || self.bambu_camera()
    }

    pub fn bambu_camera(&self) -> bool {
        self.connector == "bambu"
            && matches!(
                self.model.as_str(),
                "bambu-a1" | "bambu-a1-mini" | "bambu-p1p" | "bambu-p1s"
            )
    }
}

pub fn valid_serial(serial: &str) -> bool {
    (10..=32).contains(&serial.len())
        && serial
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Error,
    Paused,
    Cancelled,
    Done,
    Printing,
    Preparing,
    Offline,
    #[default]
    Connecting,
    Idle,
}

impl State {
    pub fn waiting(self) -> bool {
        matches!(self, Self::Paused | Self::Error)
    }

    pub fn active(self) -> bool {
        matches!(self, Self::Printing | Self::Preparing | Self::Paused)
    }
    pub fn terminal(self) -> bool {
        matches!(self, Self::Done | Self::Error | Self::Cancelled)
    }
    pub fn reachable(self) -> bool {
        !matches!(self, Self::Connecting | Self::Offline)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "Revisar",
            Self::Paused => "En pausa",
            Self::Cancelled => "Cancelada",
            Self::Done => "Terminada",
            Self::Printing => "Imprimiendo",
            Self::Preparing => "Preparando",
            Self::Offline => "Sin conexión",
            Self::Connecting => "Conectando",
            Self::Idle => "Lista",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub state: State,
    pub progress: Option<f64>,
    pub remaining: Option<u64>,
    pub job: String,
    pub job_id: String,
    pub layer: Option<u64>,
    pub layers: Option<u64>,
    pub nozzle: Option<f64>,
    pub bed: Option<f64>,
    pub detail: String,
    pub intervention: Option<Intervention>,
    pub explicit_event: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Intervention {
    pub reason: Option<&'static str>,
    pub codes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct VerifiedAddress {
    pub serial: String,
    pub ip: IpAddr,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Activity {
    pub printer_id: String,
    pub at: String,
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProgressStyle {
    #[default]
    Ring,
    Text,
    Hidden,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Appearance {
    pub progress_style: ProgressStyle,
    pub show_model: bool,
    pub show_name: bool,
    pub show_remaining: bool,
    pub show_status: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            progress_style: ProgressStyle::Ring,
            show_model: true,
            show_name: true,
            show_remaining: true,
            show_status: true,
        }
    }
}

impl Appearance {
    pub fn label(
        self,
        name: &str,
        state: State,
        progress: Option<u8>,
        remaining: Option<u64>,
    ) -> String {
        let mut parts = Vec::new();
        if self.show_name {
            parts.push(name.into());
        }
        if let (Some(value), ProgressStyle::Text) = (progress, self.progress_style) {
            parts.push(format!("{value} %"));
        } else if self.show_status
            && (progress.is_none() || self.progress_style == ProgressStyle::Hidden)
        {
            parts.push(state.label().into());
        }
        if self.show_remaining
            && state == State::Printing
            && let Some(seconds) = remaining
        {
            parts.push(minutes_text(seconds));
        }
        parts.join(" · ")
    }
}

pub fn minutes_text(seconds: u64) -> String {
    let minutes = seconds.div_ceil(60);
    if minutes >= 60 {
        format!("{} h {:02} min", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} min")
    }
}

pub fn wait_text(since: i64, now: i64) -> String {
    let minutes = now.saturating_sub(since).max(0) as u64 / 60;
    minutes_text(minutes * 60)
}

#[derive(Clone)]
pub struct Store(pub PathBuf);

impl Store {
    pub fn user() -> Result<Self> {
        let root = env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::home_dir().map(|h| h.join(".config")))
            .context("No se encontró tu carpeta de configuración.")?;
        Ok(Self(root.join("print-panel")))
    }

    pub fn read<T: DeserializeOwned + Default>(&self, name: &str) -> Result<T> {
        match File::open(self.0.join(name)) {
            Ok(file) => {
                serde_json::from_reader(file).with_context(|| format!("No se pudo leer {name}."))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
            Err(error) => Err(error).with_context(|| format!("No se pudo abrir {name}.")),
        }
    }

    pub fn write<T: ?Sized + Serialize>(&self, name: &str, value: &T) -> Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.0)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.0)?;
        serde_json::to_writer_pretty(&mut file, value)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(self.0.join(name))?;
        Ok(())
    }

    pub fn printers(&self) -> Result<Vec<Printer>> {
        self.read::<Vec<Printer>>("settings.json")?
            .into_iter()
            .map(Printer::validate)
            .collect()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Notice {
    pub active: bool,
    #[serde(deserialize_with = "empty_state")]
    pub terminal: Option<State>,
    #[serde(deserialize_with = "empty_state")]
    pub notice: Option<State>,
    pub job: String,
    pub job_id: String,
    pub notice_job: String,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: Option<Waiting>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Waiting {
    since: i64,
    job_id: String,
    job: String,
}

fn empty_state<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<State>, D::Error> {
    let value = Option::<String>::deserialize(d)?;
    match value.as_deref() {
        None | Some("") => Ok(None),
        Some(value) => {
            serde_json::from_value(Value::String(value.into())).map_err(serde::de::Error::custom)
        }
    }
}

impl Notice {
    pub fn observe(&mut self, report: &Snapshot) -> bool {
        if !report.state.reachable() {
            return false;
        }
        let now = Local::now();
        self.observe_wait(report, now.timestamp());
        let same_job = if self.job_id.is_empty() || report.job_id.is_empty() {
            self.job.is_empty() || report.job.is_empty() || self.job == report.job
        } else {
            self.job_id == report.job_id
        };
        if report.state.active() {
            self.active = true;
            self.job.clone_from(&report.job);
            self.job_id.clone_from(&report.job_id);
            self.terminal = None;
        }
        if report.state == State::Idle {
            self.active = false;
        }
        if !report.state.terminal() {
            return false;
        }
        let duplicate = self.terminal == Some(report.state) && same_job;
        let notify = !duplicate && ((self.active && same_job) || report.explicit_event);
        if notify {
            self.notice = Some(report.state);
            self.notice_job = if report.job.is_empty() {
                self.job.clone()
            } else {
                report.job.clone()
            };
            self.at = now.to_rfc3339();
        }
        self.active = false;
        self.terminal = Some(report.state);
        if !report.job.is_empty() {
            self.job.clone_from(&report.job);
        }
        if !report.job_id.is_empty() {
            self.job_id.clone_from(&report.job_id);
        }
        notify
    }

    fn observe_wait(&mut self, report: &Snapshot, now: i64) {
        if !report.state.waiting() {
            self.waiting = None;
            return;
        }
        let same_job = |waiting: &Waiting| {
            if !waiting.job_id.is_empty() && !report.job_id.is_empty() {
                waiting.job_id == report.job_id
            } else {
                waiting.job.is_empty() || report.job.is_empty() || waiting.job == report.job
            }
        };
        let waiting =
            if let Some(waiting) = self.waiting.as_mut().filter(|waiting| same_job(waiting)) {
                waiting
            } else {
                self.waiting.insert(Waiting {
                    since: now,
                    job_id: String::new(),
                    job: String::new(),
                })
            };
        if !report.job_id.is_empty() {
            waiting.job_id.clone_from(&report.job_id);
        }
        if !report.job.is_empty() {
            waiting.job.clone_from(&report.job);
        }
    }

    pub fn waiting_since(&self, state: State) -> Option<i64> {
        self.waiting
            .as_ref()
            .filter(|_| state.waiting())
            .map(|waiting| waiting.since)
    }

    pub fn tone(&self, state: State) -> State {
        if state.active() || !state.reachable() || state == State::Error {
            return state;
        }
        if let Some(notice) = self.notice
            && self.terminal == Some(notice)
        {
            return notice;
        }
        if matches!(state, State::Done | State::Cancelled) {
            State::Idle
        } else {
            state
        }
    }

    pub fn acknowledge(&mut self) {
        self.notice = None;
        self.notice_job.clear();
        self.at.clear();
    }
}

pub struct OrcaPrinter {
    pub printer: Printer,
    pub code: String,
}

fn orca_entries(file: &Path) -> Option<Vec<OrcaPrinter>> {
    let data: Value = serde_json::from_reader(File::open(file).ok()?).ok()?;
    let mut printers = Vec::new();
    for (serial, entry) in data.get("local_machines")?.as_object()? {
        let entry = entry
            .as_str()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_else(|| entry.clone());
        let field = |key| entry.get(key).and_then(Value::as_str).unwrap_or_default();
        let code = field("access_code");
        if code.is_empty() {
            continue;
        }
        let model = if let Some(model) = CATALOG.bambu_codes.get(field("printer_type")) {
            model.clone()
        } else if field("printer_agent_id")
            .to_ascii_lowercase()
            .contains("bambu")
        {
            "generic-open".into()
        } else {
            continue;
        };
        let printer = Printer {
            model,
            connector: "bambu".into(),
            serial: serial.into(),
            endpoint: field("dev_ip").into(),
            follow_orca: true,
            ..Printer::default()
        }
        .validate();
        if let Ok(printer) = printer {
            printers.push(OrcaPrinter {
                printer,
                code: code.into(),
            });
        }
    }
    Some(printers)
}

pub fn orca_printers() -> Vec<OrcaPrinter> {
    let Some(home) = env::home_dir() else {
        return Vec::new();
    };
    let mut files = [
        home.join(".config/OrcaSlicer/OrcaSlicer.conf"),
        home.join(".var/app/com.orcaslicer.OrcaSlicer/config/OrcaSlicer/OrcaSlicer.conf"),
    ];
    files.sort_by_key(|path| fs::metadata(path).and_then(|m| m.modified()).ok());
    let mut found = BTreeMap::new();
    for file in files {
        for row in orca_entries(&file).unwrap_or_default() {
            found.insert(row.printer.serial.clone(), row);
        }
    }
    found.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_survives_disconnect_and_restart_and_resets_for_a_new_job() {
        let report = |state, id: &str| Snapshot {
            state,
            job_id: id.into(),
            ..Snapshot::default()
        };
        let mut notice = Notice::default();
        notice.observe_wait(&report(State::Paused, "first"), 600);
        notice.observe(&report(State::Offline, ""));
        let saved = serde_json::to_vec(&notice).unwrap();
        let mut notice: Notice = serde_json::from_slice(&saved).unwrap();
        notice.observe_wait(&report(State::Error, "first"), 1080);
        assert_eq!(notice.waiting_since(State::Error), Some(600));
        assert_eq!(notice.waiting_since(State::Offline), None);
        assert_eq!(wait_text(600, 1120), "8 min");
        notice.observe_wait(&report(State::Paused, "second"), 1200);
        assert_eq!(notice.waiting_since(State::Paused), Some(1200));
        notice.observe(&report(State::Printing, "second"));
        assert_eq!(notice.waiting_since(State::Paused), None);
    }

    #[test]
    fn reads_python_preferences_and_profile_without_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store(directory.path().into());
        let id = "0123456789abcdef0123456789abcdef";
        let profile = serde_json::json!([{"id":id,"name":"A1","connector":"bambu","model":"bambu-a1",
            "endpoint":"192.168.1.10","serial":"FAKE000000000","follow_orca":true}]);
        store.write("settings.json", &profile).unwrap();
        let printer = store.printers().unwrap().remove(0);
        assert_eq!(printer.id, id);
        assert!(printer.follow_orca);
        assert!(printer.has_camera());
        let states = serde_json::json!({id: {"terminal":"", "notice":"error", "notice_job":"previous", "active":true}});
        store.write("state.json", &states).unwrap();
        let notices: BTreeMap<String, Notice> = store.read("state.json").unwrap();
        assert_eq!(notices[id].notice, Some(State::Error));
        assert_eq!(notices[id].terminal, None);
        let options =
            serde_json::json!({"progress_style":"text", "show_name":false, "show_remaining":false});
        store.write("appearance.json", &options).unwrap();
        let options: Appearance = store.read("appearance.json").unwrap();
        assert_eq!(
            options.label("A1", State::Printing, Some(15), Some(600)),
            "15 %"
        );
    }

    #[test]
    fn current_progress_wins_and_finish_survives_disconnect() {
        let mut notice = Notice {
            notice: Some(State::Error),
            terminal: Some(State::Error),
            ..Notice::default()
        };
        let report = |state| Snapshot {
            state,
            job_id: "job-2".into(),
            ..Snapshot::default()
        };
        notice.observe(&report(State::Printing));
        assert_eq!(notice.tone(State::Printing), State::Printing);
        notice.observe(&report(State::Offline));
        assert_eq!(notice.tone(State::Offline), State::Offline);
        assert!(notice.observe(&report(State::Done)));
        assert_eq!(notice.tone(State::Idle), State::Done);
        notice.acknowledge();
        assert!(!notice.observe(&report(State::Done)));
        assert_eq!(notice.tone(State::Idle), State::Idle);
    }

    #[test]
    fn only_accepts_private_endpoints_and_preserves_local_camera_query() {
        for target in [
            "http://8.8.8.8",
            "http://localhost",
            "http://user@127.0.0.1",
            "file://127.0.0.1/",
        ] {
            assert!(local_url(target, true).is_err());
        }
        assert!(local_url("http://[::1]/?action=stream", true).is_ok());
        assert!(local_url("http://192.168.1.10/?ignored", false).is_err());
    }
}
