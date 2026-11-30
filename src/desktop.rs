use crate::{
    art::{self, IconCanvas},
    camera,
    core::{
        Activity, Appearance, CATALOG, Intervention, Notice, Printer, ProgressStyle, Snapshot,
        State, Store, VerifiedAddress, clean, minutes_text, orca_printers, wait_text,
    },
    fleet::{Fleet, Update},
    indicator::Indicator,
    secret,
    transport::{self, Failure},
};
use anyhow::{Result, ensure};
use chrono::{DateTime, Local};
use gtk::prelude::*;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

type Shared = Rc<RefCell<Panel>>;

struct MenuRows {
    header: gtk::MenuItem,
    details: Vec<gtk::MenuItem>,
    notice: gtk::MenuItem,
    acknowledge: gtk::MenuItem,
}

struct CameraView {
    window: gtk::ApplicationWindow,
    stopped: Arc<AtomicBool>,
}

struct FleetView {
    window: gtk::ApplicationWindow,
    list: gtk::ListBox,
    summary: gtk::Label,
    activity: gtk::Label,
    rows: BTreeMap<String, FleetRow>,
    order: Rc<RefCell<BTreeMap<String, (u8, i64)>>>,
}

struct FleetRow {
    status: gtk::Label,
    detail: gtk::Label,
    progress: gtk::ProgressBar,
}

struct Panel {
    app: gtk::Application,
    demo: bool,
    store: Store,
    icons: tempfile::TempDir,
    indicator: Indicator,
    icon_canvas: IconCanvas,
    appearance: Appearance,
    printers: Vec<Printer>,
    notices: BTreeMap<String, Notice>,
    reports: BTreeMap<String, Snapshot>,
    last_seen: BTreeMap<String, DateTime<Local>>,
    endpoints: BTreeMap<String, String>,
    verified: BTreeMap<String, VerifiedAddress>,
    diagnostics: BTreeMap<String, (Failure, bool)>,
    activity: Vec<Activity>,
    workers: Fleet,
    sender: glib::Sender<Update>,
    rows: BTreeMap<String, MenuRows>,
    visual: Option<(String, State, Option<u8>, String, Appearance)>,
    editor: Option<gtk::Dialog>,
    appearance_dialog: Option<gtk::Dialog>,
    cameras: BTreeMap<String, CameraView>,
    overview: Option<FleetView>,
}

fn menu_row(menu: &gtk::Menu, label: &str) -> gtk::MenuItem {
    let item = gtk::MenuItem::with_label(label);
    menu.append(&item);
    item
}
fn info_row(menu: &gtk::Menu, label: &str) -> gtk::MenuItem {
    let item = menu_row(menu, label);
    item.set_sensitive(false);
    item
}
fn menu_action(
    menu: &gtk::Menu,
    label: &str,
    panel: &Shared,
    action: impl Fn(&Shared) + 'static,
) -> gtk::MenuItem {
    let item = menu_row(menu, label);
    let panel = Rc::downgrade(panel);
    item.connect_activate(move |_| {
        if let Some(panel) = panel.upgrade() {
            action(&panel);
        }
    });
    item
}

fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.);
    label
}

fn pixbuf(svg: &str, height: i32) -> Option<gdk_pixbuf::Pixbuf> {
    let loader = gdk_pixbuf::PixbufLoader::with_type("svg").ok()?;
    loader.connect_size_prepared(move |loader, width, existing_height| {
        if existing_height > 0 {
            loader.set_size((width * height / existing_height).max(1), height);
        }
    });
    loader.write(svg.as_bytes()).ok()?;
    loader.close().ok()?;
    loader.pixbuf()
}

fn message(parent: Option<&impl IsA<gtk::Window>>, text: &str) {
    let dialog = gtk::MessageDialog::new(
        parent,
        gtk::DialogFlags::MODAL,
        gtk::MessageType::Info,
        gtk::ButtonsType::Close,
        text,
    );
    dialog.connect_response(|dialog, _| dialog.close());
    dialog.show();
}

impl Panel {
    #[allow(deprecated)] // gtk-rs 0.18 channel dispatches telemetry on the GTK 3 main thread.
    fn start(app: &gtk::Application, demo: bool) -> Result<Shared> {
        let mut temporary = tempfile::Builder::new();
        temporary.prefix("print-panel-");
        let runtime = glib::user_runtime_dir();
        let icons = if runtime.is_dir() {
            temporary.tempdir_in(runtime)?
        } else {
            temporary.tempdir()?
        };
        let store = if demo {
            Store(icons.path().join("demo"))
        } else {
            Store::user()?
        };
        let printers = store.printers()?;
        let appearance = store.read("appearance.json").unwrap_or_default();
        let notices = store.read("state.json").unwrap_or_default();
        let verified = store.read("addresses.json").unwrap_or_default();
        let activity = store.read("activity.json").unwrap_or_default();
        let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
        let panel = Rc::new(RefCell::new(Self {
            app: app.clone(),
            demo,
            store,
            icons,
            indicator: Indicator::new(demo)?,
            icon_canvas: IconCanvas::for_tray(
                &std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
            ),
            appearance,
            printers,
            notices,
            reports: BTreeMap::new(),
            last_seen: BTreeMap::new(),
            endpoints: BTreeMap::new(),
            verified,
            diagnostics: BTreeMap::new(),
            activity,
            workers: Fleet::new(demo),
            sender,
            rows: BTreeMap::new(),
            visual: None,
            editor: None,
            appearance_dialog: None,
            cameras: BTreeMap::new(),
            overview: None,
        }));
        let weak = Rc::downgrade(&panel);
        receiver.attach(None, move |update| {
            let Some(panel) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            panel.borrow_mut().receive(update);
            glib::ControlFlow::Continue
        });
        let weak = Rc::downgrade(&panel);
        glib::timeout_add_seconds_local(15, move || {
            let Some(panel) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let mut data = panel.borrow_mut();
            if data.reports.values().any(|report| report.state.waiting()) {
                data.refresh();
            }
            glib::ControlFlow::Continue
        });
        if demo {
            Panel::demo_state(&panel, State::Printing, false);
        } else {
            let printers = panel.borrow().printers.clone();
            for printer in printers {
                panel.borrow_mut().watch(printer);
            }
            Panel::rebuild(&panel);
        }
        Ok(panel)
    }

    fn watch(&mut self, printer: Printer) {
        self.reports.insert(printer.id.clone(), Snapshot::default());
        if !self.demo {
            let initial = self
                .verified
                .get(&printer.id)
                .filter(|verified| verified.serial == printer.serial)
                .map(|verified| verified.ip);
            self.workers.start(printer, initial, self.sender.clone());
        }
    }

    fn receive(&mut self, update: Update) {
        if !self.workers.accepts(&update) {
            return;
        }
        let Some(printer) = self.printers.iter().find(|printer| printer.id == update.id) else {
            return;
        };
        let previous = self
            .reports
            .get(&update.id)
            .map_or(State::Connecting, |snapshot| snapshot.state);
        let mut watch_changed = false;
        if let Some(failure) = update.failure {
            watch_changed = self
                .diagnostics
                .insert(update.id.clone(), (failure, update.camera_available))
                != Some((failure, update.camera_available));
            if watch_changed || previous != State::Offline {
                let detail = if update.camera_available {
                    format!("{} La cámara responde por LAN.", failure.message())
                } else {
                    failure.message().into()
                };
                self.record(&update.id, "Conexión interrumpida", detail);
            }
        } else if update.snapshot.state.reachable() {
            watch_changed = self.diagnostics.remove(&update.id).is_some();
            if printer.connector == "bambu"
                && let Ok(ip) = update.endpoint.parse()
            {
                let verified = VerifiedAddress {
                    serial: printer.serial.clone(),
                    ip,
                };
                let prior = self.verified.get(&update.id);
                if prior != Some(&verified) {
                    let changed_address = prior
                        .map(|prior| prior.ip.to_string())
                        .unwrap_or_else(|| printer.endpoint.clone())
                        != update.endpoint;
                    self.verified.insert(update.id.clone(), verified);
                    if let Err(error) = self.store.write("addresses.json", &self.verified) {
                        eprintln!("No se pudo guardar la dirección verificada: {error}");
                    }
                    if changed_address {
                        self.record(&update.id, "Dirección actualizada", update.endpoint.clone());
                    }
                }
            }
            if previous == State::Offline || watch_changed {
                self.record(
                    &update.id,
                    "Conexión recuperada",
                    "La impresora vuelve a enviar su estado.".into(),
                );
            }
        }
        if update.snapshot.state.reachable()
            || update.camera_available
            || !self.endpoints.contains_key(&update.id)
        {
            self.endpoints.insert(update.id.clone(), update.endpoint);
        }
        self.report(&update.id, update.snapshot);
        if watch_changed {
            self.refresh();
        }
    }

    fn report(&mut self, id: &str, snapshot: Snapshot) {
        if snapshot.state.reachable() {
            self.last_seen.insert(id.into(), Local::now());
        }
        let record = self.notices.entry(id.into()).or_default();
        let before = record.clone();
        let notified = record.observe(&snapshot);
        let new_wait = snapshot.state.waiting()
            && before.waiting_since(snapshot.state) != record.waiting_since(snapshot.state);
        if before != *record {
            self.save_notices();
        }
        if notified || new_wait {
            let title = match snapshot.state {
                State::Error => "Impresión por revisar",
                State::Done => "Impresión terminada",
                State::Cancelled => "Impresión cancelada",
                _ => "Impresión en pausa",
            };
            let alert = snapshot.intervention.as_ref();
            let codes = alert
                .map(|alert| alert.codes.join(", "))
                .unwrap_or_default();
            let detail = [
                snapshot.job.as_str(),
                alert.and_then(|alert| alert.reason).unwrap_or_default(),
                codes.as_str(),
                snapshot.detail.as_str(),
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
            self.record(id, title, detail);
        }
        if self.reports.get(id) != Some(&snapshot) {
            self.reports.insert(id.into(), snapshot);
            self.refresh();
        }
    }

    fn record(&mut self, id: &str, title: &str, detail: String) {
        let entry = Activity {
            printer_id: id.into(),
            at: Local::now().to_rfc3339(),
            title: title.into(),
            detail,
        };
        self.activity.push(entry);
        if self.activity.len() > 80 {
            self.activity.drain(..self.activity.len() - 80);
        }
        if let Err(error) = self.store.write("activity.json", &self.activity) {
            eprintln!("No se pudo guardar la actividad: {error}");
        }
    }

    fn save_notices(&self) {
        if let Err(error) = self.store.write("state.json", &self.notices) {
            eprintln!("No se pudo guardar el estado: {error}");
        }
    }

    fn tone(&self, printer: &Printer) -> State {
        let state = self
            .reports
            .get(&printer.id)
            .map_or(State::Connecting, |s| s.state);
        self.notices
            .get(&printer.id)
            .map_or(state, |notice| notice.tone(state))
    }

    fn waiting_since(&self, printer: &Printer) -> Option<i64> {
        let state = self.reports.get(&printer.id)?.state;
        self.notices.get(&printer.id)?.waiting_since(state)
    }

    fn waiting_label(&self, printer: &Printer, snapshot: &Snapshot, since: i64) -> String {
        let mut parts = Vec::new();
        if self.appearance.show_name {
            parts.push(printer.name.clone());
        }
        if let Some(alert) = &snapshot.intervention {
            parts.push(
                alert
                    .reason
                    .unwrap_or_else(|| snapshot.state.label())
                    .into(),
            );
            if alert.reason.is_none()
                && let Some(code) = alert.codes.first()
            {
                parts.push(code.clone());
            }
        } else if snapshot.detail.is_empty() {
            parts.push(snapshot.state.label().into());
        } else {
            parts.push(clean(&snapshot.detail, 32));
        }
        parts.push(wait_text(since, Local::now().timestamp()));
        parts.join(" · ")
    }

    fn summary(&self) -> (String, State, Option<u8>, String) {
        let Some(focus) = self.printers.iter().min_by_key(|printer| {
            (
                self.waiting_since(printer).unwrap_or(i64::MAX),
                self.tone(printer),
            )
        }) else {
            return (
                "generic-open".into(),
                State::Idle,
                None,
                "Añadir impresora".into(),
            );
        };
        let tone = self.tone(focus);
        let snapshot = self.reports.get(&focus.id);
        let progress = if tone == State::Printing {
            snapshot.and_then(|s| s.progress).map(|p| p.round() as u8)
        } else {
            None
        };
        let remaining = snapshot.and_then(|s| s.remaining);
        if self.appearance.show_status
            && let (Some(since), Some(snapshot)) = (self.waiting_since(focus), snapshot)
        {
            return (
                focus.model.clone(),
                tone,
                progress,
                self.waiting_label(focus, snapshot, since),
            );
        }
        let mut label = self
            .appearance
            .label(&focus.name, tone, progress, remaining);
        if self.printers.len() > 1 && self.appearance.show_status {
            let active = self.reports.values().filter(|s| s.state.active()).count();
            let affected = self
                .printers
                .iter()
                .filter(|p| self.tone(p) == tone)
                .count();
            let plural = match tone {
                State::Done => Some("terminadas"),
                State::Error => Some("por revisar"),
                State::Paused => Some("en pausa"),
                State::Cancelled => Some("canceladas"),
                _ => None,
            };
            if affected > 1
                && let Some(plural) = plural
            {
                label = format!("{affected} {plural}");
            }
            if active > 1 || active > 0 && tone != State::Printing {
                if !label.is_empty() {
                    label.push_str(" · ");
                }
                label.push_str(&format!("{active} en curso"));
            }
        }
        (focus.model.clone(), tone, progress, label)
    }

    fn rebuild(panel: &Shared) {
        let (printers, demo) = {
            let panel = panel.borrow();
            (panel.printers.clone(), panel.demo)
        };
        let menu = gtk::Menu::new();
        let mut rows = BTreeMap::new();
        for printer in &printers {
            let (header, target) = if printers.len() == 1 {
                (info_row(&menu, &printer.name), menu.clone())
            } else {
                let header = menu_row(&menu, &printer.name);
                let target = gtk::Menu::new();
                header.set_submenu(Some(&target));
                (header, target)
            };
            let details = (0..7).map(|_| info_row(&target, "")).collect();
            let notice = info_row(&target, "");
            let id = printer.id.clone();
            let acknowledge = menu_action(&target, "Marcar como visto", panel, move |panel| {
                let mut panel = panel.borrow_mut();
                if let Some(notice) = panel.notices.get_mut(&id) {
                    notice.acknowledge();
                }
                panel.save_notices();
                panel.refresh();
            });
            if !demo {
                if printer.has_camera() {
                    let printer = printer.clone();
                    menu_action(&target, "Ver cámara…", panel, move |panel| {
                        Panel::open_camera(panel, &printer)
                    });
                }
                let edit = printer.clone();
                menu_action(&target, "Editar impresora…", panel, move |panel| {
                    open_editor(panel, Some(edit.clone()))
                });
                let retry = printer.clone();
                menu_action(&target, "Volver a conectar", panel, move |panel| {
                    let mut panel = panel.borrow_mut();
                    panel.watch(retry.clone());
                    panel.refresh();
                });
                let remove = printer.clone();
                menu_action(&target, "Quitar impresora…", panel, move |panel| {
                    confirm_remove(panel, &remove)
                });
            }
            rows.insert(
                printer.id.clone(),
                MenuRows {
                    header,
                    details,
                    notice,
                    acknowledge,
                },
            );
        }
        if !printers.is_empty() {
            menu.append(&gtk::SeparatorMenuItem::new());
        }
        menu_action(&menu, "Vista de impresoras…", panel, open_overview);
        menu_action(&menu, "Aspecto de la barra…", panel, open_appearance);
        if demo {
            let root = menu_row(&menu, "Estado de demostración");
            let choices = gtk::Menu::new();
            for state in [
                State::Printing,
                State::Done,
                State::Paused,
                State::Error,
                State::Offline,
            ] {
                menu_action(&choices, state.label(), panel, move |panel| {
                    Panel::demo_state(panel, state, false)
                });
            }
            menu_action(&choices, "Varias impresoras", panel, |panel| {
                Panel::demo_state(panel, State::Printing, true)
            });
            root.set_submenu(Some(&choices));
            menu_action(&menu, "Cerrar demostración", panel, |panel| {
                panel.borrow().app.quit()
            });
        } else {
            menu_action(&menu, "Añadir impresora…", panel, |panel| {
                open_editor(panel, None)
            });
            menu_action(&menu, "Importar desde OrcaSlicer…", panel, open_import);
        }
        menu.show_all();
        let mut data = panel.borrow_mut();
        data.rows = rows;
        data.indicator.menu(&menu);
        data.refresh();
        drop(data);
        sync_overview_rows(panel);
    }

    fn refresh(&mut self) {
        let (model, state, progress, mut label) = self.summary();
        if self.demo {
            label = if label.is_empty() {
                "Demo".into()
            } else {
                format!("Demo · {label}")
            };
        }
        let visual = (
            model.clone(),
            state,
            progress,
            label.clone(),
            self.appearance,
        );
        if self.visual.as_ref() != Some(&visual) {
            let svg = art::status_svg(&model, state, progress, self.appearance, self.icon_canvas);
            let mut hasher = DefaultHasher::new();
            svg.hash(&mut hasher);
            let path = self
                .icons
                .path()
                .join(format!("printer-{:016x}.svg", hasher.finish()));
            let result = if path.exists() {
                Ok(())
            } else {
                fs::write(&path, svg)
            };
            if result.is_ok() {
                let mut description = if label.is_empty() {
                    state.label().into()
                } else {
                    label.clone()
                };
                if let (Some(progress), ProgressStyle::Ring) =
                    (progress, self.appearance.progress_style)
                {
                    description.push_str(&format!(" · {progress} %"));
                }
                self.indicator.draw(&path, &label, &description);
                self.visual = Some(visual);
            }
        }
        for printer in &self.printers {
            let Some(rows) = self.rows.get(&printer.id) else {
                continue;
            };
            let default = Snapshot::default();
            let snapshot = self.reports.get(&printer.id).unwrap_or(&default);
            rows.header
                .set_label(&format!("{} · {}", printer.name, snapshot.state.label()));
            let details = self.details(printer, snapshot);
            for (index, row) in rows.details.iter().enumerate() {
                row.set_visible(index < details.len());
                if let Some(detail) = details.get(index) {
                    row.set_label(detail);
                }
            }
            let notice = self.notices.get(&printer.id);
            let pending = notice.and_then(|notice| notice.notice);
            rows.notice.set_visible(pending.is_some());
            rows.acknowledge.set_visible(pending.is_some());
            if let (Some(state), Some(notice)) = (pending, notice) {
                let mut line = format!("Aviso pendiente · {}", state.label());
                if let Ok(stamp) = DateTime::parse_from_rfc3339(&notice.at) {
                    line.push_str(&stamp.with_timezone(&Local).format(" · %H:%M").to_string());
                }
                if !notice.notice_job.is_empty() {
                    line.push_str(" · ");
                    line.push_str(&notice.notice_job);
                }
                rows.notice.set_label(&line);
            }
        }
        self.refresh_overview();
    }

    fn details(&self, printer: &Printer, snapshot: &Snapshot) -> Vec<String> {
        if snapshot.state == State::Offline {
            let mut rows = Vec::new();
            if !snapshot.detail.is_empty() {
                rows.push(snapshot.detail.clone());
            }
            if self
                .diagnostics
                .get(&printer.id)
                .is_some_and(|(_, camera)| *camera)
            {
                rows.push("La cámara responde por LAN.".into());
            }
            if let Some(stamp) = self.last_seen.get(&printer.id) {
                rows.push(stamp.format("Último dato · %H:%M").to_string());
            }
            return rows;
        }
        let mut rows = Vec::new();
        if snapshot.state.waiting() {
            if let Some(alert) = &snapshot.intervention {
                if let Some(reason) = alert.reason {
                    rows.push(format!("Motivo · {reason}"));
                }
                let heading = if alert.codes.len() == 1 {
                    "Código"
                } else {
                    "Códigos"
                };
                rows.push(format!("{heading} · {}", alert.codes.join(", ")));
            }
            if let Some(since) = self.waiting_since(printer) {
                rows.push(format!(
                    "Esperando desde hace {}",
                    wait_text(since, Local::now().timestamp())
                ));
            }
        }
        if !snapshot.job.is_empty() {
            rows.push(snapshot.job.clone());
        }
        let mut fields = Vec::new();
        if snapshot.state.active() {
            if let Some(progress) = snapshot.progress {
                fields.push(format!("{progress:.0} %"));
            }
            if let Some(seconds) = snapshot.remaining {
                fields.push(format!("Restan {}", minutes_text(seconds)));
            }
            if let (Some(layer), Some(layers)) = (snapshot.layer, snapshot.layers) {
                fields.push(format!("Capa {layer}/{layers}"));
            }
        }
        if !fields.is_empty() {
            rows.push(fields.join(" · "));
        }
        let mut temperatures = Vec::new();
        if let Some(nozzle) = snapshot.nozzle {
            temperatures.push(format!("Boquilla {nozzle:.0} °C"));
        }
        if let Some(bed) = snapshot.bed {
            temperatures.push(format!("Cama {bed:.0} °C"));
        }
        if !temperatures.is_empty() {
            rows.push(temperatures.join(" · "));
        }
        if !snapshot.detail.is_empty() {
            rows.push(snapshot.detail.clone());
        }
        rows
    }

    fn refresh_overview(&self) {
        let Some(view) = &self.overview else {
            return;
        };
        let mut active = 0;
        let mut ready = 0;
        let mut attention = 0;
        let mut order = BTreeMap::new();
        for printer in &self.printers {
            let Some(row) = view.rows.get(&printer.id) else {
                continue;
            };
            let default = Snapshot::default();
            let snapshot = self.reports.get(&printer.id).unwrap_or(&default);
            let tone = self.tone(printer);
            let since = self.waiting_since(printer);
            let rank = if since.is_some() {
                0
            } else {
                match tone {
                    State::Error | State::Paused => 1,
                    State::Offline => 2,
                    State::Cancelled => 3,
                    State::Printing | State::Preparing => 4,
                    State::Connecting => 5,
                    State::Done | State::Idle => 6,
                }
            };
            order.insert(printer.id.clone(), (rank, since.unwrap_or(i64::MAX)));
            active += usize::from(matches!(tone, State::Printing | State::Preparing));
            ready += usize::from(matches!(tone, State::Idle | State::Done));
            attention += usize::from(matches!(
                tone,
                State::Error | State::Paused | State::Offline | State::Cancelled
            ));
            row.status
                .set_text(&format!("{} · {}", printer.name, tone.label()));
            let details = self.details(printer, snapshot).join("\n");
            row.detail.set_text(&details);
            row.detail.set_visible(!details.is_empty());
            let progress = snapshot.progress.filter(|_| snapshot.state.active());
            row.progress.set_visible(progress.is_some());
            if let Some(progress) = progress {
                row.progress.set_fraction(progress / 100.);
            }
        }
        view.summary.set_text(&format!(
            "{active} en curso · {ready} disponibles · {attention} por revisar"
        ));
        if *view.order.borrow() != order {
            view.order.replace(order);
            view.list.invalidate_sort();
        }
        let history = self
            .activity
            .iter()
            .rev()
            .filter_map(|entry| {
                let printer = self
                    .printers
                    .iter()
                    .find(|printer| printer.id == entry.printer_id)?;
                let timestamp = DateTime::parse_from_rfc3339(&entry.at)
                    .ok()?
                    .with_timezone(&Local);
                let first = format!(
                    "{} · {} · {}",
                    timestamp.format("%d/%m %H:%M"),
                    printer.name,
                    entry.title
                );
                Some(if entry.detail.is_empty() {
                    first
                } else {
                    format!("{first}\n{}", entry.detail)
                })
            })
            .take(30)
            .collect::<Vec<_>>()
            .join("\n\n");
        view.activity.set_text(if history.is_empty() {
            "Aún no hay actividad registrada."
        } else {
            &history
        });
    }

    fn demo_state(panel: &Shared, state: State, multi: bool) {
        let mut data = panel.borrow_mut();
        let profile = |id: &str, name: &str, model: &str| Printer {
            id: id.into(),
            name: name.into(),
            model: model.into(),
            ..Printer::default()
        };
        let a1 = profile("demo-a1", "A1", "bambu-a1");
        data.printers = vec![a1];
        data.reports.clear();
        data.notices.clear();
        if multi {
            data.printers.extend([
                profile("demo-mini", "MINI", "prusa-mini"),
                profile("demo-voron", "Voron", "voron-24"),
            ]);
            for (id, progress, state) in [
                ("demo-a1", 100., State::Done),
                ("demo-mini", 32., State::Printing),
                ("demo-voron", 67., State::Printing),
            ] {
                data.report(
                    id,
                    Snapshot {
                        state,
                        progress: Some(progress),
                        job: "Trabajo de ejemplo".into(),
                        explicit_event: true,
                        ..Snapshot::default()
                    },
                );
            }
        } else {
            data.report(
                "demo-a1",
                Snapshot {
                    state,
                    progress: Some(if state == State::Done { 100. } else { 68. }),
                    remaining: Some(840),
                    job: "Soporte de bobina".into(),
                    nozzle: Some(220.),
                    bed: Some(65.),
                    layer: Some(84),
                    layers: Some(124),
                    explicit_event: true,
                    intervention: match state {
                        State::Error => Some(Intervention {
                            reason: Some("Falta filamento"),
                            codes: vec!["1200-2000-0002-0001".into()],
                        }),
                        State::Paused => Some(Intervention {
                            reason: Some("Pausa solicitada"),
                            codes: vec!["0300-8013".into()],
                        }),
                        _ => None,
                    },
                    ..Snapshot::default()
                },
            );
        }
        drop(data);
        Panel::rebuild(panel);
    }

    fn install_profile(&mut self, printer: Printer, password: &str) -> Result<()> {
        ensure!(
            !self.printers.iter().any(|other| other.id != printer.id
                && other.connector == printer.connector
                && if printer.serial.is_empty() {
                    other.endpoint == printer.endpoint
                } else {
                    other.serial == printer.serial
                }),
            "Ya tienes añadida esa impresora."
        );
        let old = self
            .printers
            .iter()
            .find(|row| row.id == printer.id)
            .cloned();
        let mut profiles = self.printers.clone();
        if let Some(profile) = profiles.iter_mut().find(|row| row.id == printer.id) {
            *profile = printer.clone();
        } else {
            profiles.push(printer.clone());
        }
        let previous_password = if password.is_empty() || old.is_none() {
            String::new()
        } else {
            secret::lookup(&printer.id)?
        };
        if !password.is_empty() {
            secret::store(&printer.id, &printer.name, password)?;
        }
        if let Err(error) = self.store.write("settings.json", &profiles) {
            if !password.is_empty() {
                if previous_password.is_empty() {
                    let _ = secret::clear(&printer.id);
                } else {
                    let _ = secret::store(&printer.id, &printer.name, &previous_password);
                }
            }
            return Err(error);
        }
        self.printers = profiles;
        if old.as_ref() != Some(&printer) || !password.is_empty() {
            if let Some(view) = self.cameras.remove(&printer.id) {
                view.stopped.store(true, Ordering::Relaxed);
                glib::idle_add_local_once(move || view.window.close());
            }
            if old.is_some_and(|other| {
                other.connector != printer.connector
                    || other.serial != printer.serial
                    || other.endpoint != printer.endpoint
            }) {
                self.notices.remove(&printer.id);
                self.endpoints.remove(&printer.id);
                self.verified.remove(&printer.id);
                let _ = self.store.write("addresses.json", &self.verified);
                self.last_seen.remove(&printer.id);
                self.save_notices();
            }
            self.watch(printer);
        }
        Ok(())
    }
}

fn activate_window(dialog: &gtk::Dialog, app: &gtk::Application, width: i32) {
    app.add_window(dialog);
    dialog.set_default_size(width, -1);
    dialog.content_area().set_border_width(16);
    dialog.content_area().set_spacing(10);
}

fn open_appearance(panel: &Shared) {
    let data = panel.borrow();
    if let Some(window) = &data.appearance_dialog {
        window.present();
        return;
    }
    let app = data.app.clone();
    let appearance = data.appearance;
    let sample = data.printers.first().cloned().unwrap_or_else(|| Printer {
        name: "A1".into(),
        model: "bambu-a1".into(),
        ..Printer::default()
    });
    drop(data);
    let dialog = gtk::Dialog::builder().title("Aspecto de la barra").build();
    activate_window(&dialog, &app, 380);
    let area = dialog.content_area();
    area.add(&label("Vista previa"));
    let preview = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(b".preview-bar { background: #191e27; border-radius: 6px; padding: 8px; } .preview-label { color: #f5f7fa; }");
    let context = preview.style_context();
    context.add_class("preview-bar");
    context.add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    let image = gtk::Image::new();
    let preview_label = label("");
    preview_label.style_context().add_class("preview-label");
    preview_label
        .style_context()
        .add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    preview.pack_start(&image, false, false, 0);
    preview.pack_start(&preview_label, false, false, 0);
    area.add(&preview);
    let options = gtk::ComboBoxText::new();
    for (key, title) in [
        ("ring", "Porcentaje dentro del anillo"),
        ("text", "Porcentaje en texto"),
        ("hidden", "Ocultar el porcentaje"),
    ] {
        options.append(Some(key), title);
    }
    let selection = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    selection.pack_start(&label("Progreso"), false, false, 0);
    selection.pack_start(&options, true, true, 0);
    area.add(&selection);
    let switches = [
        "Mostrar dibujo de la impresora",
        "Mostrar nombre de la impresora",
        "Mostrar tiempo restante",
        "Mostrar texto de estado",
    ]
    .map(gtk::CheckButton::with_label);
    for control in &switches {
        area.add(control);
    }
    let read = {
        let options = options.downgrade();
        let switches = switches.each_ref().map(|control| control.downgrade());
        move || Appearance {
            progress_style: match options
                .upgrade()
                .and_then(|control| control.active_id())
                .as_deref()
            {
                Some("text") => ProgressStyle::Text,
                Some("hidden") => ProgressStyle::Hidden,
                _ => ProgressStyle::Ring,
            },
            show_model: switches[0]
                .upgrade()
                .is_some_and(|control| control.is_active()),
            show_name: switches[1]
                .upgrade()
                .is_some_and(|control| control.is_active()),
            show_remaining: switches[2]
                .upgrade()
                .is_some_and(|control| control.is_active()),
            show_status: switches[3]
                .upgrade()
                .is_some_and(|control| control.is_active()),
        }
    };
    let load = {
        let options = options.clone();
        let switches = switches.clone();
        move |value: Appearance| {
            options.set_active_id(Some(match value.progress_style {
                ProgressStyle::Ring => "ring",
                ProgressStyle::Text => "text",
                ProgressStyle::Hidden => "hidden",
            }));
            for (control, checked) in switches.iter().zip([
                value.show_model,
                value.show_name,
                value.show_remaining,
                value.show_status,
            ]) {
                control.set_active(checked);
            }
        }
    };
    load(appearance);
    let update = {
        let read = read.clone();
        move || {
            let appearance = read();
            image.set_from_pixbuf(
                pixbuf(
                    &art::status_svg(
                        &sample.model,
                        State::Printing,
                        Some(15),
                        appearance,
                        IconCanvas::Natural,
                    ),
                    20,
                )
                .as_ref(),
            );
            preview_label.set_text(&appearance.label(
                &sample.name,
                State::Printing,
                Some(15),
                Some(720),
            ));
        }
    };
    update();
    let signal = update.clone();
    options.connect_changed(move |_| signal());
    for control in &switches {
        let signal = update.clone();
        control.connect_toggled(move |_| signal());
    }
    let feedback = label("");
    area.add(&feedback);
    dialog.add_button("Restablecer", gtk::ResponseType::Reject);
    dialog.add_button("Cancelar", gtk::ResponseType::Cancel);
    dialog.add_button("Guardar", gtk::ResponseType::Ok);
    dialog.set_default_response(gtk::ResponseType::Ok);
    let weak = Rc::downgrade(panel);
    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Reject {
            load(Appearance::default());
            return;
        }
        if response == gtk::ResponseType::Ok
            && let Some(panel) = weak.upgrade()
        {
            let mut panel = panel.borrow_mut();
            let appearance = read();
            if panel.store.write("appearance.json", &appearance).is_err() {
                feedback.set_text("No se pudo guardar el aspecto de la barra.");
                return;
            }
            panel.appearance = appearance;
            panel.refresh();
        }
        dialog.close();
    });
    let weak = Rc::downgrade(panel);
    dialog.connect_destroy(move |_| {
        if let Some(panel) = weak.upgrade() {
            panel.borrow_mut().appearance_dialog = None;
        }
    });
    panel.borrow_mut().appearance_dialog = Some(dialog.clone());
    dialog.show_all();
    dialog.present();
}

fn field(grid: &gtk::Grid, row: i32, title: &str, widget: &impl IsA<gtk::Widget>) -> gtk::Label {
    let title = label(title);
    title.set_mnemonic_widget(Some(widget));
    widget.set_hexpand(true);
    grid.attach(&title, 0, row, 1, 1);
    grid.attach(widget, 1, row, 1, 1);
    title
}

fn open_editor(panel: &Shared, existing: Option<Printer>) {
    let data = panel.borrow();
    if let Some(window) = &data.editor {
        window.present();
        return;
    }
    let app = data.app.clone();
    drop(data);
    let dialog = gtk::Dialog::builder()
        .title(if existing.is_some() {
            "Editar impresora"
        } else {
            "Añadir impresora"
        })
        .build();
    activate_window(&dialog, &app, 510);
    let area = dialog.content_area();
    let grid = gtk::Grid::builder()
        .row_spacing(8)
        .column_spacing(12)
        .build();
    area.add(&grid);
    let connector = gtk::ComboBoxText::new();
    for key in ["bambu", "moonraker", "octoprint", "prusalink"] {
        connector.append(Some(key), &CATALOG.connectors[key]);
    }
    let model = gtk::ComboBoxText::new();
    let preview = gtk::Image::new();
    preview.set_valign(gtk::Align::Start);
    grid.attach(&preview, 2, 0, 1, 4);
    let name = gtk::Entry::builder()
        .placeholder_text("Nombre en la barra")
        .max_length(42)
        .build();
    let endpoint = gtk::Entry::builder()
        .placeholder_text("Dirección de red local")
        .max_length(253)
        .build();
    let serial = gtk::Entry::builder().max_length(32).build();
    let user = gtk::Entry::new();
    let password = gtk::Entry::builder()
        .visibility(false)
        .max_length(256)
        .build();
    if existing.is_some() {
        password.set_placeholder_text(Some("Vacío para conservar la actual"));
    }
    let camera = gtk::Entry::builder()
        .placeholder_text("URL local JPEG/MJPEG, opcional")
        .max_length(512)
        .build();
    let follow =
        gtk::CheckButton::with_label("Actualizar la dirección y el código desde OrcaSlicer");
    field(&grid, 0, "Conexión", &connector);
    field(&grid, 1, "Modelo", &model);
    field(&grid, 2, "Nombre", &name);
    field(&grid, 3, "Dirección", &endpoint);
    let serial_title = field(&grid, 4, "Número de serie", &serial);
    let user_title = field(&grid, 5, "Usuario", &user);
    let password_title = field(&grid, 6, "Credencial", &password);
    field(&grid, 7, "Cámara", &camera);
    grid.attach(&follow, 0, 8, 3, 1);
    let feedback = label("");
    feedback.set_line_wrap(true);
    area.add(&feedback);
    let update_fields = {
        let model = model.clone();
        let serial = serial.clone();
        let follow = follow.clone();
        let user = user.clone();
        move |connector: &gtk::ComboBoxText| {
            let previous = model.active_id();
            let connector = connector.active_id().unwrap_or_else(|| "bambu".into());
            model.remove_all();
            for key in &CATALOG.order {
                let entry = &CATALOG.models[key];
                if entry.sources.iter().any(|source| source == &connector) {
                    model.append(Some(key), &entry.name);
                }
            }
            if !model.set_active_id(previous.as_deref()) {
                model.set_active(Some(0));
            }
            let bambu = connector == "bambu";
            let prusa = connector == "prusalink";
            serial.set_visible(bambu);
            serial_title.set_visible(bambu);
            follow.set_visible(bambu);
            user.set_visible(prusa);
            user_title.set_visible(prusa);
            password_title.set_text(if bambu {
                "Código LAN"
            } else if prusa {
                "Clave API o contraseña"
            } else {
                "Clave API"
            });
        }
    };
    connector.connect_changed(update_fields.clone());
    model.connect_changed(move |model| {
        if let Some(key) = model.active_id() {
            preview.set_from_pixbuf(pixbuf(&art::model_svg(&key, "#6d99c6"), 80).as_ref());
        }
    });
    connector.set_active_id(Some(existing.as_ref().map_or("bambu", |p| &p.connector)));
    if let Some(printer) = &existing {
        model.set_active_id(Some(&printer.model));
        name.set_text(&printer.name);
        endpoint.set_text(&printer.endpoint);
        serial.set_text(&printer.serial);
        user.set_text(&printer.username);
        camera.set_text(&printer.camera_url);
        follow.set_active(printer.follow_orca);
    }
    dialog.add_button("Cancelar", gtk::ResponseType::Cancel);
    dialog.add_button("Probar conexión", gtk::ResponseType::Apply);
    dialog.add_button("Guardar", gtk::ResponseType::Ok);
    let weak = Rc::downgrade(panel);
    let id = existing.map_or_else(String::new, |p| p.id);
    let selected_connector = connector.clone();
    #[allow(deprecated)]
    dialog.connect_response(move |dialog, response| {
        if !matches!(response, gtk::ResponseType::Ok | gtk::ResponseType::Apply) {
            dialog.close();
            return;
        }
        let Some(panel) = weak.upgrade() else {
            return;
        };
        let printer = Printer {
            id: id.clone(),
            name: name.text().into(),
            connector: selected_connector.active_id().unwrap_or_default().into(),
            model: model.active_id().unwrap_or_default().into(),
            endpoint: endpoint.text().into(),
            serial: serial.text().into(),
            username: user.text().into(),
            follow_orca: follow.is_active(),
            camera_url: camera.text().into(),
        }
        .validate();
        let printer = match printer {
            Ok(printer) => printer,
            Err(error) => {
                feedback.set_text(&error.to_string());
                return;
            }
        };
        let value = password.text().trim().to_owned();
        if response == gtk::ResponseType::Apply {
            dialog.set_response_sensitive(gtk::ResponseType::Apply, false);
            feedback.set_text("Comprobando la conexión…");
            let (send, receive) = glib::MainContext::channel(glib::Priority::DEFAULT);
            let feedback = feedback.downgrade();
            let dialog = dialog.downgrade();
            receive.attach(None, move |result: String| {
                if let Some(feedback) = feedback.upgrade() {
                    feedback.set_text(&result);
                }
                if let Some(dialog) = dialog.upgrade() {
                    dialog.set_response_sensitive(gtk::ResponseType::Apply, true);
                }
                glib::ControlFlow::Break
            });
            thread::spawn(move || {
                let (target, existing) = transport::resolve(&printer, None);
                let result = match transport::test(
                    &target,
                    if value.is_empty() { &existing } else { &value },
                ) {
                    Ok(snapshot) => format!("Conexión correcta · {}", snapshot.state.label()),
                    Err(error) => error.message().into(),
                };
                let _ = send.send(result);
            });
        } else {
            if printer.connector == "bambu"
                && value.is_empty()
                && !printer.follow_orca
                && secret::lookup(&printer.id).unwrap_or_default().is_empty()
            {
                feedback.set_text("Introduce el código LAN de Bambu.");
                return;
            }
            let result = panel.borrow_mut().install_profile(printer, &value);
            match result {
                Ok(()) => {
                    dialog.close();
                    Panel::rebuild(&panel);
                }
                Err(error) => feedback.set_text(&error.to_string()),
            }
        }
    });
    let weak = Rc::downgrade(panel);
    dialog.connect_destroy(move |_| {
        if let Some(panel) = weak.upgrade() {
            panel.borrow_mut().editor = None;
        }
    });
    panel.borrow_mut().editor = Some(dialog.clone());
    dialog.show_all();
    update_fields(&connector);
    dialog.present();
}

fn open_import(panel: &Shared) {
    let available = {
        let panel = panel.borrow();
        orca_printers()
            .into_iter()
            .filter(|item| {
                !panel
                    .printers
                    .iter()
                    .any(|p| p.serial == item.printer.serial)
            })
            .collect::<Vec<_>>()
    };
    if available.is_empty() {
        message(
            None::<&gtk::Window>,
            "OrcaSlicer no tiene perfiles Bambu LAN nuevos para importar.",
        );
        return;
    }
    let app = panel.borrow().app.clone();
    let dialog = gtk::Dialog::builder()
        .title("Importar desde OrcaSlicer")
        .build();
    activate_window(&dialog, &app, 390);
    let options = gtk::ComboBoxText::new();
    for row in &available {
        options.append_text(&format!("{} · {}", row.printer.name, row.printer.endpoint));
    }
    options.set_active(Some(0));
    dialog.content_area().add(&options);
    let feedback = label("");
    dialog.content_area().add(&feedback);
    dialog.add_button("Cancelar", gtk::ResponseType::Cancel);
    dialog.add_button("Importar", gtk::ResponseType::Ok);
    let weak = Rc::downgrade(panel);
    dialog.connect_response(move |dialog, response| {
        if response != gtk::ResponseType::Ok {
            dialog.close();
            return;
        }
        if let (Some(panel), Some(item)) = (
            weak.upgrade(),
            options.active().and_then(|i| available.get(i as usize)),
        ) {
            let result = panel
                .borrow_mut()
                .install_profile(item.printer.clone(), &item.code);
            match result {
                Ok(()) => {
                    dialog.close();
                    Panel::rebuild(&panel);
                }
                Err(error) => feedback.set_text(&error.to_string()),
            }
        }
    });
    dialog.show_all();
    dialog.present();
}

fn confirm_remove(panel: &Shared, printer: &Printer) {
    let dialog = gtk::MessageDialog::new(
        None::<&gtk::Window>,
        gtk::DialogFlags::MODAL,
        gtk::MessageType::Question,
        gtk::ButtonsType::OkCancel,
        &format!("¿Quitar {} de Print Panel?", printer.name),
    );
    let weak = Rc::downgrade(panel);
    let id = printer.id.clone();
    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Ok
            && let Some(panel) = weak.upgrade()
        {
            let mut data = panel.borrow_mut();
            let new: Vec<_> = data
                .printers
                .iter()
                .filter(|p| p.id != id)
                .cloned()
                .collect();
            match data.store.write("settings.json", &new) {
                Err(error) => message(Some(dialog), &error.to_string()),
                Ok(()) => {
                    data.printers = new;
                    data.workers.stop(&id);
                    data.reports.remove(&id);
                    data.notices.remove(&id);
                    data.endpoints.remove(&id);
                    data.last_seen.remove(&id);
                    data.verified.remove(&id);
                    data.diagnostics.remove(&id);
                    let _ = data.store.write("addresses.json", &data.verified);
                    data.save_notices();
                    if let Err(error) = secret::clear(&id) {
                        message(Some(dialog), &error.to_string());
                    }
                    if let Some(view) = data.cameras.remove(&id) {
                        view.stopped.store(true, Ordering::Relaxed);
                        glib::idle_add_local_once(move || view.window.close());
                    }
                    drop(data);
                    Panel::rebuild(&panel);
                }
            }
        }
        dialog.close();
    });
    dialog.show();
}

#[derive(Default)]
struct CameraBuffer {
    frame: Option<Vec<u8>>,
    failure: Option<String>,
}

impl Panel {
    fn open_camera(panel: &Shared, printer: &Printer) {
        let data = panel.borrow();
        if let Some(view) = data.cameras.get(&printer.id) {
            view.window.present();
            return;
        }
        let window = gtk::ApplicationWindow::builder()
            .application(&data.app)
            .title(format!("Cámara · {}", printer.name))
            .default_width(720)
            .default_height(540)
            .build();
        drop(data);
        let layout = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let picture = gtk::Image::new();
        let viewport = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        viewport.add(&picture);
        layout.pack_start(&viewport, true, true, 0);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_margin_start(10);
        footer.set_margin_end(10);
        footer.set_margin_bottom(8);
        let status = label("Conectando con la cámara…");
        let retry = gtk::Button::with_label("Reintentar");
        footer.pack_start(&status, true, true, 0);
        footer.pack_end(&retry, false, false, 0);
        layout.pack_end(&footer, false, false, 0);
        window.add(&layout);
        let stopped = Arc::new(AtomicBool::new(false));
        let buffer = Arc::new(Mutex::new(CameraBuffer::default()));
        let launch = {
            let stopped = stopped.clone();
            let buffer = buffer.clone();
            let id = printer.id.clone();
            let printer = printer.clone();
            let panel = Rc::downgrade(panel);
            let status = status.clone();
            let retry = retry.downgrade();
            move || {
                status.set_text("Conectando con la cámara…");
                if let Some(retry) = retry.upgrade() {
                    retry.hide();
                }
                let Some(panel) = panel.upgrade() else {
                    return;
                };
                let known = panel
                    .borrow()
                    .endpoints
                    .get(&id)
                    .and_then(|raw| raw.parse().ok());
                let printer = printer.clone();
                let stop = stopped.clone();
                let buffer = buffer.clone();
                thread::spawn(move || {
                    let (target, code) = transport::resolve(&printer, known);
                    if let Err(error) = camera::stream(&target, &code, &stop, |frame| {
                        buffer.lock().expect("camera inbox").frame = Some(frame)
                    }) && !stop.load(Ordering::Relaxed)
                    {
                        buffer.lock().expect("camera inbox").failure = Some(error.to_string());
                    }
                });
            }
        };
        let start = launch.clone();
        retry.connect_clicked(move |_| start());
        let cancel = stopped.clone();
        let id = printer.id.clone();
        let weak = Rc::downgrade(panel);
        window.connect_destroy(move |_| {
            cancel.store(true, Ordering::Relaxed);
            if let Some(panel) = weak.upgrade() {
                panel.borrow_mut().cameras.remove(&id);
            }
        });
        let cancel = stopped.clone();
        glib::timeout_add_local(Duration::from_millis(120), move || {
            if cancel.load(Ordering::Relaxed) {
                return glib::ControlFlow::Break;
            }
            let (frame, failure) = {
                let mut slot = buffer.lock().expect("camera inbox");
                (slot.frame.take(), slot.failure.take())
            };
            if let Some(frame) = frame
                && let Ok(loader) = gdk_pixbuf::PixbufLoader::with_type("jpeg")
            {
                let width = viewport.allocated_width().max(240);
                let height = viewport.allocated_height().max(180);
                loader.connect_size_prepared(move |loader, x, y| {
                    if x > 0 && y > 0 {
                        let scale = (f64::from(width.min(1200)) / f64::from(x))
                            .min(f64::from(height.min(1200)) / f64::from(y))
                            .min(1.);
                        loader.set_size(
                            (f64::from(x) * scale).round().max(1.) as i32,
                            (f64::from(y) * scale).round().max(1.) as i32,
                        );
                    }
                });
                if loader.write(&frame).is_ok() && loader.close().is_ok() {
                    picture.set_from_pixbuf(loader.pixbuf().as_ref());
                    status.set_text("En directo");
                }
            }
            if let Some(failure) = failure {
                status.set_text(&failure);
                retry.show();
            }
            glib::ControlFlow::Continue
        });
        panel.borrow_mut().cameras.insert(
            printer.id.clone(),
            CameraView {
                window: window.clone(),
                stopped,
            },
        );
        window.show_all();
        launch();
        window.present();
    }
}

pub fn run(demo: bool, add: bool) -> Result<()> {
    let id = if demo {
        "org.printpanel.Demo"
    } else {
        "org.printpanel.App"
    };
    let app = gtk::Application::new(Some(id), gio::ApplicationFlags::HANDLES_COMMAND_LINE);
    let panel = Rc::new(RefCell::new(None));
    let hold = Rc::new(RefCell::new(None));
    let error = Rc::new(RefCell::new(None));
    let setup = panel.clone();
    let kept = hold.clone();
    let failure = error.clone();
    app.connect_startup(move |app| match Panel::start(app, demo) {
        Ok(panel) => {
            setup.borrow_mut().replace(panel);
            kept.borrow_mut().replace(app.hold());
            let app = app.downgrade();
            glib::unix_signal_add_local(15, move || {
                if let Some(app) = app.upgrade() {
                    app.quit();
                }
                glib::ControlFlow::Break
            });
        }
        Err(error) => {
            failure.borrow_mut().replace(error);
            app.quit();
        }
    });
    let displayed = panel.clone();
    app.connect_command_line(move |_, command| {
        if command.arguments().iter().any(|arg| arg == "--add")
            && !demo
            && let Some(panel) = displayed.borrow().clone()
        {
            open_editor(&panel, None);
        }
        0
    });
    let args = if add {
        vec!["print-panel", "--add"]
    } else {
        vec!["print-panel"]
    };
    let code = app.run_with_args(&args);
    panel.borrow_mut().take();
    hold.borrow_mut().take();
    if let Some(error) = error.borrow_mut().take() {
        return Err(error);
    }
    ensure!(
        code == glib::ExitCode::SUCCESS,
        "Print Panel no pudo iniciar la sesión gráfica."
    );
    Ok(())
}

fn open_overview(panel: &Shared) {
    let data = panel.borrow();
    if let Some(view) = &data.overview {
        view.window.present();
        return;
    }
    let window = gtk::ApplicationWindow::builder()
        .application(&data.app)
        .title("Print Panel · Impresoras")
        .default_width(570)
        .default_height(440)
        .build();
    drop(data);
    let notebook = gtk::Notebook::new();
    let printers = gtk::Box::new(gtk::Orientation::Vertical, 10);
    printers.set_border_width(14);
    let summary = label("");
    summary.style_context().add_class("dim-label");
    printers.pack_start(&summary, false, false, 0);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    let order = Rc::new(RefCell::new(BTreeMap::new()));
    let sorting = order.clone();
    list.set_sort_func(Some(Box::new(move |left, right| {
        let sorting = sorting.borrow();
        let left = left.widget_name();
        let right = right.widget_name();
        sorting
            .get(left.as_str())
            .unwrap_or(&(u8::MAX, i64::MAX))
            .cmp(sorting.get(right.as_str()).unwrap_or(&(u8::MAX, i64::MAX)))
            .then_with(|| left.cmp(&right)) as i32
    })));
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.add(&list);
    printers.pack_start(&scroll, true, true, 0);
    notebook.append_page(&printers, Some(&gtk::Label::new(Some("Impresoras"))));
    let activity = label("Aún no hay actividad registrada.");
    activity.set_yalign(0.);
    activity.set_line_wrap(true);
    activity.set_selectable(true);
    let log = gtk::Box::new(gtk::Orientation::Vertical, 0);
    log.set_border_width(14);
    log.add(&activity);
    let log_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    log_scroll.add(&log);
    notebook.append_page(&log_scroll, Some(&gtk::Label::new(Some("Actividad"))));
    window.add(&notebook);
    window.show_all();
    let weak = Rc::downgrade(panel);
    window.connect_destroy(move |_| {
        if let Some(panel) = weak.upgrade() {
            panel.borrow_mut().overview = None;
        }
    });
    panel.borrow_mut().overview = Some(FleetView {
        window: window.clone(),
        list,
        summary,
        activity,
        rows: BTreeMap::new(),
        order,
    });
    sync_overview_rows(panel);
    window.present();
}

fn sync_overview_rows(panel: &Shared) {
    let data = panel.borrow();
    let Some(view) = &data.overview else {
        return;
    };
    let list = view.list.clone();
    let demo = data.demo;
    let printers = data.printers.clone();
    drop(data);
    for child in list.children() {
        list.remove(&child);
    }
    let mut rows = BTreeMap::new();
    if printers.is_empty() {
        let empty = label("Añade una impresora desde el indicador.");
        empty.set_margin_start(8);
        empty.set_margin_top(8);
        list.add(&empty);
    }
    for printer in printers {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.set_margin_start(8);
        row.set_margin_end(8);
        row.set_margin_top(8);
        row.set_margin_bottom(8);
        let picture = gtk::Image::from_pixbuf(
            pixbuf(&art::model_svg(&printer.model, "#668db2"), 48).as_ref(),
        );
        row.pack_start(&picture, false, false, 0);
        let info = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let status = label("");
        status.style_context().add_class("heading");
        let detail = label("");
        detail.set_line_wrap(true);
        let progress = gtk::ProgressBar::new();
        info.pack_start(&status, false, false, 0);
        info.pack_start(&detail, false, false, 0);
        info.pack_start(&progress, false, false, 0);
        row.pack_start(&info, true, true, 0);
        if !demo && printer.has_camera() {
            let button = gtk::Button::with_label("Cámara");
            button.set_valign(gtk::Align::Center);
            let weak = Rc::downgrade(panel);
            let printer = printer.clone();
            button.connect_clicked(move |_| {
                if let Some(panel) = weak.upgrade() {
                    Panel::open_camera(&panel, &printer);
                }
            });
            row.pack_end(&button, false, false, 0);
        }
        let item = gtk::ListBoxRow::new();
        item.set_widget_name(&printer.id);
        item.add(&row);
        list.add(&item);
        rows.insert(
            printer.id,
            FleetRow {
                status,
                detail,
                progress,
            },
        );
    }
    list.show_all();
    let mut data = panel.borrow_mut();
    if let Some(view) = data.overview.as_mut() {
        view.rows = rows;
    }
    data.refresh_overview();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display and a session bus"]
    fn opens_appearance_editor_and_live_fleet_in_demo() {
        gtk::init().unwrap();
        let app = gtk::Application::new(
            Some("org.printpanel.Integration"),
            gio::ApplicationFlags::NON_UNIQUE,
        );
        app.register(gio::Cancellable::NONE).unwrap();
        let panel = Panel::start(&app, true).unwrap();
        open_appearance(&panel);
        open_editor(&panel, None);
        open_overview(&panel);
        Panel::demo_state(&panel, State::Printing, true);
        {
            let data = panel.borrow();
            let view = data.overview.as_ref().unwrap();
            assert_eq!(view.rows.len(), 3);
            assert!(view.summary.text().contains("2 en curso"));
            assert!(view.activity.text().contains("Impresión terminada"));
            assert!(data.appearance_dialog.is_some());
            assert!(data.editor.is_some());
        }
        {
            let mut data = panel.borrow_mut();
            let runout = transport::from_bambu(&serde_json::json!({"gcode_state":"PAUSE",
                "hms":[{"attr":0x12002000,"code":0x00020001}]}))
            .unwrap();
            data.report("demo-a1", runout);
            let newer = Snapshot {
                state: State::Paused,
                job_id: "other".into(),
                ..Snapshot::default()
            };
            data.report("demo-voron", newer);
            let mut older = serde_json::to_value(&data.notices["demo-voron"]).unwrap();
            older["waiting"]["since"] = (Local::now().timestamp() - 8 * 60 - 5).into();
            data.notices
                .insert("demo-voron".into(), serde_json::from_value(older).unwrap());
            data.refresh();
            let label = data.summary().3;
            assert_eq!(label, "Voron · En pausa · 8 min");
            let view = data.overview.as_ref().unwrap();
            assert_eq!(
                view.list.row_at_index(0).unwrap().widget_name(),
                "demo-voron"
            );
            let details = view.rows["demo-a1"].detail.text();
            assert!(details.contains("Falta filamento"));
            assert!(details.contains("1200-2000-0002-0001"));
        }
        let appearance = panel.borrow().appearance_dialog.clone().unwrap();
        appearance.response(gtk::ResponseType::Ok);
        let saved: Appearance = panel.borrow().store.read("appearance.json").unwrap();
        assert_eq!(saved, Appearance::default());
        let window = panel.borrow().overview.as_ref().unwrap().window.clone();
        window.close();
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }
    }
}
