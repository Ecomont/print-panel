use crate::core::{Appearance, CATALOG, ProgressStyle, State};
use std::{f64::consts::TAU, path::Path};

const INK: &str = "#dbe6f1";

fn accent(state: State) -> &'static str {
    match state {
        State::Printing | State::Preparing => "#55a5ff",
        State::Done => "#4cda9c",
        State::Paused => "#f6bc60",
        State::Error => "#ff707e",
        State::Cancelled => "#ff987d",
        State::Offline | State::Connecting => "#a1b1c3",
        State::Idle => INK,
    }
}
fn badge(state: State) -> Option<&'static str> {
    Some(match state {
        State::Done => "m22.3 26 2.4 2.4 4-4.5",
        State::Paused => "M24 24v5m3-5v5",
        State::Error => "M25.5 23.8v3.2m0 2h.01",
        State::Cancelled => "m23.5 24.5 4 4m0-4-4 4",
        State::Offline => "M23 26.5h5",
        _ => return None,
    })
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn model(key: &str) -> &crate::core::Model {
    CATALOG
        .models
        .get(key)
        .unwrap_or(&CATALOG.models["generic-open"])
}

fn silhouette(model: &crate::core::Model, color: &str, bold: bool) -> String {
    CATALOG.drawings[&model.silhouette][usize::from(bold)].replace("__ACCENT__", color)
}

fn ring(value: u8) -> String {
    let circumference = TAU * 13.6;
    let arc = if value == 0 {
        String::new()
    } else {
        let filled = circumference * f64::from(value) / 100.;
        format!(
            r##"<circle cx="16" cy="16" r="13.6" stroke="#82d5ff" stroke-width="3.4" transform="rotate(-90 16 16)" stroke-dasharray="{filled:.3} {circumference:.3}"/>"##
        )
    };
    let font_size = if value == 100 { 10.5 } else { 12.5 };
    let y = 16. + 0.35 * font_size;
    format!(
        r##"<circle cx="16" cy="16" r="15.4" fill="#111e2d"/><circle cx="16" cy="16" r="13.6" stroke="#61748b" stroke-width="3.4"/>{arc}<text x="16" y="{y:.2}" text-anchor="middle" fill="#fff" font-family="sans-serif" font-size="{font_size}" font-weight="bold">{value}%</text>"##
    )
}

pub fn status_svg(key: &str, state: State, progress: Option<u8>, appearance: Appearance) -> String {
    let model = model(key);
    let title = escape(&model.name);
    let color = accent(state);
    let progress = progress
        .filter(|_| state == State::Printing && appearance.progress_style == ProgressStyle::Ring);
    let mut artwork = String::new();
    if appearance.show_model {
        let model_color = if progress.is_some() { INK } else { color };
        artwork = format!(
            r#"<g transform="translate(1 1) scale(1.25)">{}</g>"#,
            silhouette(model, model_color, true)
        );
    }
    let (view, width, height) = if let Some(value) = progress {
        if appearance.show_model {
            artwork.push_str(&format!(
                r#"<g transform="translate(36 0)">{}</g>"#,
                ring(value)
            ));
            (68, 42, 20)
        } else {
            artwork = ring(value);
            (32, 96, 96)
        }
    } else {
        if let Some(glyph) = badge(state) {
            let (position, transform) = if appearance.show_model {
                (r#"cx="24.5" cy="25" r="6.15""#, "translate(-1 -1.5)")
            } else {
                (
                    r#"cx="16" cy="16" r="12""#,
                    "translate(16 16) scale(1.6) translate(-25.5 -26.5)",
                )
            };
            artwork.push_str(&format!(r##"<circle {position} fill="#101d2c" stroke="{color}" stroke-width="1.45"/><g transform="{transform}" stroke="{color}" stroke-width="2.2"><path d="{glyph}"/></g>"##));
        } else if !appearance.show_model {
            artwork = format!(r#"<circle cx="16" cy="16" r="6" fill="{color}"/>"#);
        }
        (32, 96, 96)
    };
    let title = progress.map_or(title.clone(), |p| format!("{title} · {p} %"));
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {view} 32" width="{width}" height="{height}" fill="none" stroke-linecap="round" stroke-linejoin="round"><title>{title}</title>{artwork}</svg>"#
    )
}

pub fn model_svg(key: &str, color: &str) -> String {
    let model = model(key);
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="144" height="144" fill="none" stroke-linecap="round" stroke-linejoin="round"><title>{}</title>{}</svg>"#,
        escape(&model.name),
        silhouette(model, color, false)
    )
}

pub fn export(path: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(path)?;
    for model in &CATALOG.order {
        std::fs::write(
            path.join(format!("{model}.svg")),
            model_svg(model, "#356d9b"),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exports_all_models_and_keeps_progress_separate() {
        let directory = tempfile::tempdir().unwrap();
        export(directory.path()).unwrap();
        assert_eq!(
            std::fs::read_dir(directory.path()).unwrap().count(),
            CATALOG.order.len()
        );
        let a1 = status_svg("bambu-a1", State::Printing, Some(15), Appearance::default());
        assert!(a1.contains("viewBox=\"0 0 68 32\""));
        assert!(a1.contains(">15%</text>"));
        assert!(a1.contains("translate(36 0)"));
        let mut no_model = Appearance::default();
        no_model.show_model = false;
        assert!(!status_svg("bambu-a1", State::Printing, Some(15), no_model).contains("polygon"));
        assert_ne!(
            model_svg("bambu-a1", "#fff"),
            model_svg("bambu-a1-mini", "#fff")
        );
    }
}
