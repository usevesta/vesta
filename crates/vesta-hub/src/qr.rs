//! QR codes for the Hub's own screen: the Hub encodes, the panel only
//! draws the modules with the theme's colours ([`QrMatrix`]).
//!
//! What goes into a code here is usually a secret (the pairing link, a
//! sign-in link), so nothing in this module logs its input and
//! [`QrError`] never carries it.

use std::fmt;

use qrcode::{Color, EcLevel, QrCode};
use vesta_core::QrMatrix;

/// Error correction level M (about 15 % of the code can be misread).
///
/// The code is shown on a screen and scanned from about half a metre: it
/// cannot get dirty or torn, so the high levels (Q, H) would only add
/// modules, and smaller modules are what makes a wall screen hard to scan.
/// L would be one size smaller still, but M keeps a margin for glare and
/// for the moiré a phone camera sees on a display. A pairing link (about
/// 100 characters of base64url, so byte mode) fits in 41 to 45 modules per
/// side at M.
const LEVEL: EcLevel = EcLevel::M;

/// `text` does not fit in a QR code (longer than about 2 300 bytes). Says
/// nothing about the text itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QrError;

impl fmt::Display for QrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the text does not fit in a QR code")
    }
}

impl std::error::Error for QrError {}

/// `text` as a QR code: the smallest version that holds it at level M,
/// without a quiet zone (the panel adds the margin). The same text always
/// gives the same matrix.
pub(crate) fn qr_matrix(text: &str) -> Result<QrMatrix, QrError> {
    let code = QrCode::with_error_correction_level(text.as_bytes(), LEVEL).map_err(|_| QrError)?;
    let size = u16::try_from(code.width()).map_err(|_| QrError)?;
    let modules = code
        .into_colors()
        .into_iter()
        .map(|module| if module == Color::Dark { '1' } else { '0' })
        .collect();
    Ok(QrMatrix { size, modules })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shaped like a pairing link: 56 bytes of payload after the `#`.
    const LINK: &str = "https://pair.vesta.invalid/p#AQEjRWeJq83vASNFZ4mrze8BI0VniavN7wEjRWeJq83v_ty6mHZUMhD-3LqYdlQyEMAAAgoflA";

    fn dark(matrix: &QrMatrix, x: usize, y: usize) -> bool {
        matrix.modules.as_bytes()[y * usize::from(matrix.size) + x] == b'1'
    }

    /// What a phone's camera does: the matrix, with its quiet zone, read
    /// back by an independent decoder.
    fn scan(matrix: &QrMatrix) -> String {
        const QUIET: usize = 4;
        const SCALE: usize = 4;
        let size = usize::from(matrix.size);
        let side = (size + 2 * QUIET) * SCALE;
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(side, side, |x, y| {
            let (x, y) = (x / SCALE, y / SCALE);
            let inside = (QUIET..QUIET + size).contains(&x) && (QUIET..QUIET + size).contains(&y);
            if inside && dark(matrix, x - QUIET, y - QUIET) {
                0
            } else {
                255
            }
        });
        let grids = image.detect_grids();
        assert_eq!(grids.len(), 1, "exactly one code on the screen");
        grids[0].decode().unwrap().1
    }

    #[test]
    fn a_pairing_link_reads_back_from_its_code() {
        let matrix = qr_matrix(LINK).unwrap();
        assert_eq!(scan(&matrix), LINK);
        let size = usize::from(matrix.size);
        assert_eq!(matrix.modules.len(), size * size);
        assert!(matrix.modules.bytes().all(|m| m == b'0' || m == b'1'));
        assert!(
            (41..=45).contains(&size),
            "{size} modules: small enough to scan from a wall"
        );
    }

    #[test]
    fn codes_have_finder_patterns_and_no_quiet_zone() {
        let matrix = qr_matrix(LINK).unwrap();
        let size = usize::from(matrix.size);
        assert_eq!((size - 17) % 4, 0, "a valid QR size");
        // The three 7×7 finder patterns sit in the very corners: a dark
        // ring, a light ring, a dark 3×3 centre.
        for (left, top) in [(0, 0), (size - 7, 0), (0, size - 7)] {
            for y in 0..7 {
                for x in 0..7 {
                    let ring = x.min(y).min(6 - x).min(6 - y);
                    assert_eq!(
                        dark(&matrix, left + x, top + y),
                        ring != 1,
                        "finder at ({left}, {top}), module ({x}, {y})"
                    );
                }
            }
        }
    }

    #[test]
    fn the_same_text_always_gives_the_same_code() {
        assert_eq!(qr_matrix(LINK).unwrap(), qr_matrix(LINK).unwrap());
        let other = LINK.replace("AQEj", "AQEk");
        assert_ne!(qr_matrix(LINK).unwrap(), qr_matrix(&other).unwrap());
        assert_eq!(scan(&qr_matrix(&other).unwrap()), other);
        // Short texts work too (smallest code: 21 modules).
        assert_eq!(qr_matrix("vesta").unwrap().size, 21);
    }

    #[test]
    fn text_that_does_not_fit_is_refused_without_echoing_it() {
        let long = "x".repeat(4000);
        let error = qr_matrix(&long).unwrap_err();
        assert!(!error.to_string().contains("xxx"));
        assert!(!format!("{error:?}").contains("xxx"));
    }
}
