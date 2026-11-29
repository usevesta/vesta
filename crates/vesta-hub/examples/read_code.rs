//! Reads the "Add a phone" code a panel shows, for a phone on a computer
//! (the `phone` example of `vesta-link`), which has no camera to scan it.
//!
//! ```sh
//! # a screenshot of the panel with the code on screen (PNG)
//! cargo run -p vesta-hub --example read_code -- code.png \
//!   | cargo run -p vesta-link --features client --example phone -- join /tmp/vesta-phone
//! # or what the hub gives its panel (`GET /api/v1/pairing`, or just its `window.qr`)
//! cargo run -p vesta-hub --example read_code -- pairing.json | ...
//! ```
//!
//! What the code holds (the pairing link, a secret) goes to standard output
//! and nowhere else: pipe it straight into `phone join`, never into a
//! terminal, a file or the shell's history. Errors never quote it.
//!
//! The code on screen is drawn in the theme's colours, light on dark in a
//! dark theme: both ways are tried.

#![allow(clippy::print_stdout)]

use std::io::{BufReader, Write};
use std::path::Path;
use std::process::ExitCode;

use vesta_core::{PairingStatus, QrMatrix};

fn main() -> ExitCode {
    let Some(path) = std::env::args_os().nth(1) else {
        eprintln!("usage: read_code <screenshot.png | pairing.json>");
        return ExitCode::FAILURE;
    };
    let path = Path::new(&path);
    let read = if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        read_screenshot(path)
    } else {
        read_matrix(path)
    };
    match read {
        Ok(text) => {
            let mut out = std::io::stdout().lock();
            if out.write_all(text.as_bytes()).is_err() || out.flush().is_err() {
                eprintln!("could not write the code to standard output");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// A screenshot: every pixel as light (255) or dark (0), both ways round.
fn read_screenshot(path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|error| format!("cannot open it: {error}"))?;
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder
        .read_info()
        .map_err(|error| format!("not a PNG image: {error}"))?;
    let size = reader
        .output_buffer_size()
        .ok_or("the image is too large")?;
    let mut pixels = vec![0; size];
    let frame = reader
        .next_frame(&mut pixels)
        .map_err(|error| format!("cannot read the image: {error}"))?;
    let (width, height) = (frame.width as usize, frame.height as usize);
    let channels = frame.color_type.samples();
    let stride = frame.line_size;
    let luma = |x: usize, y: usize| -> u8 {
        let at = y * stride + x * channels;
        let pixel = &pixels[at..at + channels.min(3)];
        let sum: usize = pixel.iter().map(|&value| usize::from(value)).sum();
        u8::try_from(sum / pixel.len()).unwrap_or(u8::MAX)
    };
    for inverted in [false, true] {
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| {
            let value = luma(x, y);
            if inverted { u8::MAX - value } else { value }
        });
        for grid in image.detect_grids() {
            if let Ok((_, text)) = grid.decode() {
                return Ok(text);
            }
        }
    }
    Err("no code found in the image".to_owned())
}

/// The modules the hub gives its panel, drawn with a quiet zone.
fn read_matrix(path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("cannot read it: {error}"))?;
    let qr = match serde_json::from_str::<PairingStatus>(&text) {
        Ok(status) => status.window.ok_or("no code is shown right now")?.qr,
        Err(_) => serde_json::from_str::<QrMatrix>(&text)
            .map_err(|_| "neither a pairing status nor a code")?,
    };
    const QUIET: usize = 4;
    const SCALE: usize = 4;
    let size = usize::from(qr.size);
    if qr.modules.len() != size * size {
        return Err("the code's modules do not make a square".to_owned());
    }
    let side = (size + 2 * QUIET) * SCALE;
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(side, side, |x, y| {
        let (x, y) = (x / SCALE, y / SCALE);
        let inside = (QUIET..QUIET + size).contains(&x) && (QUIET..QUIET + size).contains(&y);
        let dark = inside && qr.modules.as_bytes()[(y - QUIET) * size + (x - QUIET)] == b'1';
        if dark { 0 } else { 255 }
    });
    let grid = image
        .detect_grids()
        .into_iter()
        .next()
        .ok_or("no code found")?;
    grid.decode()
        .map(|(_, text)| text)
        .map_err(|_| "the code could not be read".to_owned())
}
