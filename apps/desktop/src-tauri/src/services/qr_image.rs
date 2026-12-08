//! QR image encoding for the **mock** login path.
//!
//! The real login path serves the SSO-provided PNG bytes unchanged (same-origin, see
//! [`crate::server`]); this module only exists so the feature-gated mock service and the
//! E2E tests can produce a genuine, scannable QR code that encodes a Xiaomi login URL. The
//! test suite decodes it with `rqrr` to prove it really is a QR code and not a placeholder
//! rectangle.

use std::io::Cursor;

/// Login URL encoded into the synthetic mock QR code.
///
/// It is the same Xiaomi SSO long-polling endpoint the real create step calls; scanning it
/// with a phone would open Xiaomi's login page. No account, token or device data is in it.
pub const MOCK_QR_LOGIN_URL: &str =
    "https://account.xiaomi.com/longPolling/loginUrl?sid=xiaomiio&_json=true&mock=1";

/// Why a QR PNG could not be produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrImageError {
    /// The payload is too large or otherwise not encodable.
    Encode,
    /// The PNG encoder failed.
    Png,
}

/// Encodes `text` as a PNG QR code with `pixels` pixels per module (quiet zone included).
pub fn encode_qr_png(text: &str, pixels: u32) -> Result<Vec<u8>, QrImageError> {
    let pixels = pixels.clamp(2, 16);
    let code = qrcode::QrCode::new(text.as_bytes()).map_err(|_| QrImageError::Encode)?;
    let image = code
        .render::<image::Luma<u8>>()
        .quiet_zone(true)
        .module_dimensions(pixels, pixels)
        .build();
    let mut bytes = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(Cursor::new(&mut bytes));
    image::DynamicImage::ImageLuma8(image)
        .write_with_encoder(encoder)
        .map_err(|_| QrImageError::Png)?;
    Ok(bytes)
}

/// Encodes the synthetic mock login QR.
pub fn mock_login_qr_png() -> Result<Vec<u8>, QrImageError> {
    encode_qr_png(MOCK_QR_LOGIN_URL, 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decodes a PNG QR back to text (dev-dependency `rqrr` + `image`).
    fn decode(png: &[u8]) -> String {
        let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .expect("png is decodable")
            .to_luma8();
        let mut prepared = rqrr::PreparedImage::prepare(image);
        let grids = prepared.detect_grids();
        assert_eq!(grids.len(), 1, "exactly one QR grid");
        let (_meta, content) = grids[0].decode().expect("QR is decodable");
        content
    }

    #[test]
    fn mock_png_is_a_real_qr_with_the_login_url() {
        let png = mock_login_qr_png().expect("encode");
        assert_eq!(
            &png[..8],
            &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
            "PNG signature"
        );
        assert_eq!(decode(&png), MOCK_QR_LOGIN_URL);
    }

    #[test]
    fn oversized_payloads_are_refused() {
        let huge = "x".repeat(8_000);
        assert_eq!(encode_qr_png(&huge, 8).err(), Some(QrImageError::Encode));
    }
}
