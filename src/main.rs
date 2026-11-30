mod art;
mod camera;
mod core;
mod desktop;
mod discovery;
mod fleet;
mod indicator;
mod secret;
mod transport;

use anyhow::{Context, Result, bail};
use std::{env, path::Path};

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("--version") => println!("Print Panel {} (Rust)", env!("CARGO_PKG_VERSION")),
        Some("--help") => println!(
            "Print Panel\n  --add             Añadir una impresora\n  --demo            Mostrar datos de demostración\n  --probe           Comprobar los perfiles locales\n  --probe-camera    Comprobar las cámaras configuradas\n  --probe-recovery  Probar la recuperación de una Bambu por su número de serie\n  --export-models DIRECTORIO\n  --version"
        ),
        Some("--export-models") => art::export(Path::new(
            &args.next().context("Falta el directorio de destino.")?,
        ))?,
        Some("--probe") => {
            let printers = core::Store::user()?.printers()?;
            if printers.is_empty() {
                bail!("No hay impresoras configuradas.");
            }
            let mut ok = true;
            for printer in printers {
                let (target, secret) = transport::resolve(&printer, None);
                match transport::test(&target, &secret) {
                    Ok(snapshot) => println!("{}: {}", printer.name, snapshot.state.label()),
                    Err(error) => {
                        println!("{}: {}", printer.name, error.message());
                        ok = false;
                    }
                }
            }
            if !ok {
                bail!("Alguna impresora no devolvió su estado.");
            }
        }
        Some("--probe-camera") => {
            use std::sync::atomic::{AtomicBool, Ordering};
            let mut found = false;
            for printer in core::Store::user()?
                .printers()?
                .into_iter()
                .filter(core::Printer::has_camera)
            {
                found = true;
                let (target, secret) = transport::resolve(&printer, None);
                let stop = AtomicBool::new(false);
                camera::stream(&target, &secret, &stop, |_| {
                    stop.store(true, Ordering::Relaxed)
                })?;
                println!("{}: cámara accesible", printer.name);
            }
            if !found {
                bail!("No hay cámaras configuradas.");
            }
        }
        Some("--probe-recovery") => fleet::probe_recovery(&core::Store::user()?)?,
        None => desktop::run(false, false)?,
        Some("--add") => desktop::run(false, true)?,
        Some("--demo") => desktop::run(true, false)?,
        Some(_) => bail!("Inicia con --help."),
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
