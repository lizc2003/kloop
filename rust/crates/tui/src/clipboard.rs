//! OS clipboard image paste (plan 38 slice 3).
//!
//! Bound to **Ctrl+V / Alt+V** — terminals keep Cmd+V for their own text paste,
//! so a distinct key reads the system clipboard directly (the same choice Claude
//! Code and codex make). Two clipboard forms are handled: a copied image *file*
//! (Finder) arrives as a path list and is validated the same way `--image` is; a
//! screenshot or browser copy arrives as raw *RGBA* data, which is PNG-encoded
//! before validation. Both end at core's shared image ingestion, so the wire
//! block is identical to `--image`'s.

use kloop_protocol::ContentBlock;
use kloop_protocol::ImageSource;

/// Read an image off the OS clipboard. Returns a human error string when the
/// clipboard is unavailable or holds no image (the common case — a text
/// clipboard — so the caller notes it, not fails).
pub fn clipboard_image() -> Result<ImageSource, String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("clipboard unavailable: {e}"))?;

    // A copied image FILE (e.g. from Finder) is a path list; read its bytes and
    // validate them exactly like `--image`. Preferred when present. The paths go
    // through the same guarded read as a pasted/dragged path: a FIFO, device, or
    // oversized file is skipped without being read into memory.
    if let Ok(files) = cb.get().file_list()
        && let Some(source) = image_from_files(files)
    {
        return Ok(source);
    }

    // Raw image DATA (a screenshot, a browser copy) arrives as RGBA; encode PNG.
    let img = cb
        .get_image()
        .map_err(|e| format!("no image on the clipboard: {e}"))?;
    let png = encode_png(img.width, img.height, &img.bytes)
        .ok_or_else(|| "could not encode the clipboard image".to_string())?;
    image_source_from_bytes(&png)
}

/// The first usable image among a clipboard file list. Every path is read
/// through the same bounded, non-blocking guard as a pasted path; a bad entry
/// is skipped so one oversized or special file does not hide a later image.
fn image_from_files(files: impl IntoIterator<Item = std::path::PathBuf>) -> Option<ImageSource> {
    files.into_iter().find_map(|path| {
        let bytes = super::read_image_bytes(&path).ok()?;
        image_source_from_bytes(&bytes).ok()
    })
}

/// Validate image bytes through core's shared ingestion (the one `--image`
/// uses) into the source the composer holds.
pub(crate) fn image_source_from_bytes(bytes: &[u8]) -> Result<ImageSource, String> {
    match kloop_core::image::image_block_from_bytes(bytes).map_err(|e| e.to_string())? {
        ContentBlock::Image { source } => Ok(source),
        other => Err(format!(
            "image ingestion produced a non-image block: {other:?}"
        )),
    }
}

/// Encode raw RGBA8 pixels into PNG bytes. `None` if the buffer is not exactly
/// `width * height * 4` (a malformed clipboard read) or encoding fails.
fn encode_png(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    if rgba.len() != width.checked_mul(height)?.checked_mul(4)? {
        return None;
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width as u32, height as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().ok()?;
        writer.write_image_data(rgba).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RGBA pixels encode to a PNG whose bytes core accepts as an Image block —
    /// the same path a real clipboard read takes after arboard hands back RGBA.
    #[test]
    fn rgba_encodes_to_a_valid_png_block() {
        let rgba = [255u8, 0, 0, 255].repeat(4); // 2x2 opaque red
        let png = encode_png(2, 2, &rgba).unwrap();
        assert_eq!(
            &png[..8],
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
            "png magic header"
        );
        let block = kloop_core::image::image_block_from_bytes(&png).unwrap();
        assert!(matches!(block, ContentBlock::Image { .. }));
    }

    #[test]
    fn a_mismatched_rgba_buffer_is_rejected() {
        assert!(encode_png(2, 2, &[0; 3]).is_none());
    }

    /// A clipboard file list is untrusted input: a directory, a FIFO, or a file
    /// far over the image cap is skipped, and a real image after them still
    /// loads. The oversized file is sparse, so reading it whole would be
    /// immediate rather than bounded by the test's own patience.
    #[test]
    fn clipboard_file_lists_skip_unreadable_and_oversized_entries() {
        let root =
            std::env::temp_dir().join(format!("kloop-clipboard-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let dir = root.join("dir.png");
        std::fs::create_dir(&dir).unwrap();
        let big = root.join("big.png");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(100 * 1024 * 1024)
            .unwrap();

        let png = root.join("ok.png");
        let rgba = [255u8, 0, 0, 255].repeat(4);
        std::fs::write(&png, encode_png(2, 2, &rgba).unwrap()).unwrap();

        let mut files = vec![dir, big];
        #[cfg(unix)]
        {
            let fifo = root.join("fifo.png");
            let status = std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("mkfifo is part of POSIX");
            assert!(status.success(), "mkfifo failed");
            files.push(fifo);
        }
        files.push(png);

        match image_from_files(files) {
            Some(ImageSource::Base64 { media_type, .. }) => assert_eq!(media_type, "image/png"),
            other => panic!("expected the trailing PNG, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
