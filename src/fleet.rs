use crate::{
    core::{Printer, Snapshot, State, local_ip},
    discovery::Discovery,
    transport::{self, Failure},
};
use std::{
    collections::BTreeMap,
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub struct Update {
    pub id: String,
    pub stopped: Arc<AtomicBool>,
    pub snapshot: Snapshot,
    pub failure: Option<Failure>,
    pub endpoint: String,
    pub camera_available: bool,
}

struct Worker {
    stopped: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    serial: String,
}

pub struct Fleet {
    workers: BTreeMap<String, Worker>,
    discovery: Option<Discovery>,
}

impl Fleet {
    pub fn new(demo: bool) -> Self {
        Self {
            workers: BTreeMap::new(),
            discovery: (!demo).then(Discovery::start),
        }
    }

    pub fn start(
        &mut self,
        printer: Printer,
        initial: Option<IpAddr>,
        updates: glib::Sender<Update>,
    ) {
        self.stop(&printer.id);
        let id = printer.id.clone();
        let serial = printer.serial.clone();
        let discovery = self.discovery.clone();
        if let Some(source) = &discovery
            && !serial.is_empty()
        {
            source.watch(&serial);
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let cancelled = stopped.clone();
        let worker = thread::spawn(move || {
            let mut delay = 3;
            let mut known = initial.filter(|ip| local_ip(*ip));
            while !cancelled.load(Ordering::Relaxed) {
                let (primary, secret) = transport::resolve(&printer, None);
                let discovered = discovery
                    .as_ref()
                    .and_then(|source| source.latest(&printer.serial));
                let mut candidates = Vec::new();
                if printer.connector == "bambu" {
                    candidates.extend(
                        [known, discovered]
                            .into_iter()
                            .flatten()
                            .map(|ip| ip.to_string()),
                    );
                }
                candidates.extend([primary.endpoint.clone(), printer.endpoint.clone()]);
                let mut tried = Vec::new();
                let mut last = None;
                let send = |endpoint, snapshot, failure, camera_available| {
                    if !cancelled.load(Ordering::Relaxed) {
                        let _ = updates.send(Update {
                            id: printer.id.clone(),
                            stopped: cancelled.clone(),
                            snapshot,
                            failure,
                            endpoint,
                            camera_available,
                        });
                    }
                };
                for endpoint in candidates {
                    if cancelled.load(Ordering::Relaxed) || tried.contains(&endpoint) {
                        continue;
                    }
                    tried.push(endpoint.clone());
                    let mut target = primary.clone();
                    target.endpoint = endpoint.clone();
                    let mut observed = false;
                    let result =
                        transport::monitor(&target, &secret, &cancelled, false, |snapshot| {
                            observed |= snapshot.state.reachable();
                            if observed {
                                known = endpoint.parse().ok();
                            }
                            send(endpoint.clone(), snapshot, None, false);
                        });
                    if let Err(failure) = result {
                        last = Some((target, failure));
                    }
                    if observed {
                        delay = 3;
                        break;
                    }
                    if last.as_ref().is_some_and(|(_, status)| {
                        matches!(status, Failure::Credentials | Failure::Telemetry)
                    }) {
                        break;
                    }
                }
                if let Some((target, failure)) = last
                    && !cancelled.load(Ordering::Relaxed)
                {
                    let mut camera_target = target.clone();
                    if let Some(verified) = known {
                        camera_target.endpoint = verified.to_string();
                    }
                    let camera_available = camera_target.bambu_camera()
                        && camera_target.camera_url.is_empty()
                        && transport::bambu_socket(
                            &camera_target,
                            6000,
                            Duration::from_millis(850),
                        )
                        .is_ok();
                    send(
                        camera_target.endpoint,
                        Snapshot {
                            state: State::Offline,
                            detail: failure.message().into(),
                            ..Snapshot::default()
                        },
                        Some(failure),
                        camera_available,
                    );
                }
                if let Some(source) = &discovery
                    && !printer.serial.is_empty()
                {
                    source.search();
                }
                let deadline = Instant::now() + Duration::from_secs(delay);
                while !cancelled.load(Ordering::Relaxed)
                    && let Some(wait) = deadline.checked_duration_since(Instant::now())
                {
                    if discovery
                        .as_ref()
                        .and_then(|source| source.latest(&printer.serial))
                        != discovered
                    {
                        break;
                    }
                    thread::park_timeout(wait.min(Duration::from_secs(1)));
                }
                delay = (delay * 2).min(45);
            }
        });
        self.workers.insert(
            id,
            Worker {
                stopped,
                thread: worker,
                serial,
            },
        );
    }

    pub fn accepts(&self, update: &Update) -> bool {
        self.workers
            .get(&update.id)
            .is_some_and(|worker| Arc::ptr_eq(&worker.stopped, &update.stopped))
    }

    pub fn stop(&mut self, id: &str) {
        if let Some(worker) = self.workers.remove(id) {
            worker.stopped.store(true, Ordering::Relaxed);
            worker.thread.thread().unpark();
            if let Some(discovery) = &self.discovery
                && !worker.serial.is_empty()
            {
                discovery.unwatch(&worker.serial);
            }
        }
    }
}

impl Drop for Fleet {
    fn drop(&mut self) {
        for id in self.workers.keys().cloned().collect::<Vec<_>>() {
            self.stop(&id);
        }
    }
}

#[allow(deprecated)]
pub fn probe_recovery(store: &crate::core::Store) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use std::{cell::Cell, rc::Rc};
    let mut printer = store
        .printers()?
        .into_iter()
        .find(|row| row.connector == "bambu")
        .context("Añade una Bambu para probar la recuperación.")?;
    let name = printer.name.clone();
    let name_in_callback = name.clone();
    let simulation = "127.0.0.2";
    printer.endpoint = simulation.into();
    printer.follow_orca = false;
    let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
    let main = glib::MainLoop::new(None, false);
    let completed = Rc::new(Cell::new(false));
    let result = completed.clone();
    let event_loop = main.clone();
    let source = receiver.attach(None, move |update: Update| {
        if update.snapshot.state.reachable() && update.endpoint != simulation {
            println!(
                "{} recuperada por número de serie: {}",
                name_in_callback,
                update.snapshot.state.label()
            );
            result.set(true);
            event_loop.quit();
        }
        glib::ControlFlow::Continue
    });
    let mut fleet = Fleet::new(false);
    fleet.start(printer, None, sender);
    let stop_after = {
        let main = main.clone();
        glib::timeout_add_local_once(Duration::from_secs(28), move || main.quit())
    };
    main.run();
    if completed.get() {
        stop_after.remove();
    }
    source.remove();
    ensure!(
        completed.get(),
        "No se pudo recuperar {name} desde una dirección obsoleta simulada."
    );
    Ok(())
}
