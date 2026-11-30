use crate::{
    core::{Printer, local_url},
    transport::{bambu_socket, local_http, temporary_io},
};
use anyhow::{Context, Result, bail, ensure};
use curl::easy::List;
use std::{
    cell::RefCell,
    io::{Read, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const MAX_FRAME: usize = 4 * 1024 * 1024;

fn authentication(code: &str) -> Result<[u8; 80]> {
    ensure!(
        !code.is_empty() && code.len() <= 32 && code.is_ascii() && !code.as_bytes().contains(&0),
        "Revisa el código LAN de la cámara."
    );
    let mut packet = [0_u8; 80];
    packet[..4].copy_from_slice(&0x40_u32.to_le_bytes());
    packet[4..8].copy_from_slice(&0x3000_u32.to_le_bytes());
    packet[16..20].copy_from_slice(b"bblp");
    packet[48..48 + code.len()].copy_from_slice(code.as_bytes());
    Ok(packet)
}

fn valid_jpeg(data: &[u8]) -> bool {
    data.starts_with(b"\xff\xd8") && data.ends_with(b"\xff\xd9")
}

fn exact(stream: &mut impl Read, data: &mut [u8], stop: &AtomicBool) -> Result<bool> {
    let mut received = 0;
    let deadline = Instant::now() + Duration::from_secs(9);
    while received < data.len() {
        if stop.load(Ordering::Relaxed) {
            return Ok(false);
        }
        ensure!(
            Instant::now() < deadline,
            "La cámara tardó demasiado en enviar imagen."
        );
        match stream.read(&mut data[received..]) {
            Ok(0) => bail!("La cámara cerró la transmisión."),
            Ok(size) => received += size,
            Err(error) if temporary_io(&error) => continue,
            Err(_) => bail!("Se interrumpió la conexión de la cámara."),
        }
    }
    Ok(true)
}

fn bambu(
    printer: &Printer,
    code: &str,
    stop: &AtomicBool,
    mut present: impl FnMut(Vec<u8>),
) -> Result<()> {
    let mut packet = authentication(code)?;
    let mut stream = bambu_socket(printer, 6000, Duration::from_secs(4))
        .map_err(|e| anyhow::anyhow!(e.message()))?;
    stream
        .write_all(&packet)
        .context("La cámara no aceptó la conexión.")?;
    packet.fill(0);
    stream
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(650)))?;
    let mut header = [0; 16];
    while exact(&mut stream, &mut header, stop)? {
        let size = u32::from_le_bytes(header[..4].try_into()?) as usize;
        ensure!(
            (4..=MAX_FRAME).contains(&size),
            "La cámara devolvió un tamaño de fotograma inválido."
        );
        let mut frame = vec![0; size];
        if !exact(&mut stream, &mut frame, stop)? {
            break;
        }
        ensure!(valid_jpeg(&frame), "La cámara no envió un JPEG válido.");
        present(frame);
    }
    Ok(())
}

fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
    data.windows(needle.len())
        .position(|window| window == needle)
}

#[derive(Default)]
struct Decoder {
    boundary: Option<Vec<u8>>,
    jpeg: bool,
    frame: Vec<u8>,
    size: Option<usize>,
    in_body: bool,
}

impl Decoder {
    fn content_type(&mut self, header: &str) {
        let mut parts = header.split(';');
        let kind = parts.next().unwrap_or_default().trim();
        self.jpeg = kind.eq_ignore_ascii_case("image/jpeg");
        if kind.eq_ignore_ascii_case("multipart/x-mixed-replace") {
            self.boundary = parts
                .filter_map(|p| p.trim().split_once('='))
                .find(|(key, _)| key.trim().eq_ignore_ascii_case("boundary"))
                .map(|(_, value)| value.trim().trim_matches('"'))
                .filter(|token| {
                    (1..=70).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic())
                })
                .map(|token| format!("--{token}").into_bytes());
        }
    }

    fn feed(&mut self, chunk: &[u8], present: &mut impl FnMut(Vec<u8>)) -> Result<()> {
        ensure!(
            self.frame.len() + chunk.len() <= MAX_FRAME + 32_768,
            "El fotograma de la cámara es demasiado grande."
        );
        self.frame.extend_from_slice(chunk);
        if self.jpeg {
            return Ok(());
        }
        let boundary = self
            .boundary
            .as_deref()
            .context("La dirección debe servir JPEG o MJPEG.")?;
        loop {
            if !self.in_body {
                let Some(start) = find(&self.frame, boundary) else {
                    return Ok(());
                };
                let Some(end) = find(&self.frame[start..], b"\r\n\r\n") else {
                    ensure!(
                        self.frame.len() - start < 16_384,
                        "Cabecera MJPEG demasiado grande."
                    );
                    return Ok(());
                };
                ensure!(end <= 16_384, "Cabecera MJPEG demasiado grande.");
                let header = String::from_utf8_lossy(&self.frame[start..start + end]);
                self.size = header
                    .lines()
                    .filter_map(|row| row.split_once(':'))
                    .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                    .map(|(_, size)| size.trim().parse::<usize>())
                    .transpose()?;
                ensure!(
                    self.size.is_none_or(|n| (4..=MAX_FRAME).contains(&n)),
                    "Tamaño MJPEG inválido."
                );
                self.frame.drain(..start + end + 4);
                self.in_body = true;
            }
            let length = if let Some(length) = self.size {
                length
            } else if let Some(next) = find(&self.frame, boundary) {
                if self.frame[..next].ends_with(b"\r\n") {
                    next - 2
                } else {
                    next
                }
            } else {
                return Ok(());
            };
            if self.frame.len() < length {
                return Ok(());
            }
            let frame: Vec<_> = self.frame.drain(..length).collect();
            ensure!(valid_jpeg(&frame), "La cámara no envió un JPEG válido.");
            present(frame);
            self.in_body = false;
        }
    }
}

fn http(printer: &Printer, stop: &AtomicBool, mut present: impl FnMut(Vec<u8>)) -> Result<()> {
    let url = local_url(&printer.camera_url, true)?;
    while !stop.load(Ordering::Relaxed) {
        let mut easy = local_http(url.as_str())?;
        easy.low_speed_limit(1)?;
        easy.low_speed_time(Duration::from_secs(8))?;
        easy.progress(true)?;
        let mut headers = List::new();
        headers.append("Cache-Control: no-cache")?;
        headers.append("Accept: image/jpeg, multipart/x-mixed-replace")?;
        easy.http_headers(headers)?;
        let decoder = RefCell::new(Decoder::default());
        let mut failure = None;
        let result = {
            let mut transfer = easy.transfer();
            transfer.progress_function(|_, _, _, _| !stop.load(Ordering::Relaxed))?;
            transfer.header_function(|header| {
                if let Ok(line) = std::str::from_utf8(header)
                    && let Some((key, content)) = line.split_once(':')
                    && key.eq_ignore_ascii_case("content-type")
                {
                    decoder.borrow_mut().content_type(content);
                }
                true
            })?;
            transfer.write_function(|chunk| {
                match decoder.borrow_mut().feed(chunk, &mut present) {
                    Ok(()) => Ok(chunk.len()),
                    Err(error) => {
                        failure = Some(error);
                        Ok(0)
                    }
                }
            })?;
            transfer.perform()
        };
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let status = easy.response_code()?;
        if status != 0 {
            ensure!(status == 200, "La cámara devolvió HTTP {status}.");
        }
        if let Some(error) = failure {
            return Err(error);
        }
        result.context("La cámara no responde o se interrumpió la conexión.")?;
        let decoder = decoder.into_inner();
        ensure!(
            decoder.jpeg && valid_jpeg(&decoder.frame),
            "La cámara cerró la transmisión."
        );
        present(decoder.frame);
        std::thread::sleep(Duration::from_millis(800));
    }
    Ok(())
}

pub fn stream(
    printer: &Printer,
    code: &str,
    stop: &AtomicBool,
    present: impl FnMut(Vec<u8>),
) -> Result<()> {
    if printer.camera_url.is_empty() {
        bambu(printer, code, stop, present)
    } else {
        http(printer, stop, present)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn writes_bambu_frame_handshake_and_rejects_invalid_credentials() {
        let packet = authentication("synthetic").unwrap();
        assert_eq!(&packet[..8], &[0x40, 0, 0, 0, 0, 0x30, 0, 0]);
        assert_eq!(&packet[16..20], b"bblp");
        assert!(authentication("x\0").is_err());
    }
    #[test]
    fn parses_fragmented_mjpeg_with_and_without_length() {
        let mut decoder = Decoder::default();
        decoder.content_type("multipart/x-mixed-replace; boundary=mock");
        let data = b"--mock\r\nContent-Length: 5\r\n\r\n\xff\xd8a\xff\xd9\r\n--mock\r\nContent-Type: image/jpeg\r\n\r\n\xff\xd8b\xff\xd9\r\n--mock--\r\n";
        let mut frames = Vec::new();
        for chunk in data.chunks(7) {
            decoder
                .feed(chunk, &mut |frame| frames.push(frame))
                .unwrap();
        }
        assert_eq!(
            frames,
            [b"\xff\xd8a\xff\xd9".to_vec(), b"\xff\xd8b\xff\xd9".to_vec()]
        );
    }
}
