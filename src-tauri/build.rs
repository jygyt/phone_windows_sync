use std::fs;
use std::path::Path;

/// Generates a crisp 32x32 32-bit BGRA rounded indigo/blue chat-sync `.ico`
/// if `icons/icon.ico` does not exist yet, ensuring `tauri_build::build()` and
/// Windows `rc.exe` always succeed cleanly.
fn ensure_windows_ico(ico_path: &Path) {
    if ico_path.exists() {
        return;
    }
    if let Some(parent) = ico_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let w: u32 = 32;
    let h: u32 = 32;
    let mut pixels = vec![0u8; (w * h * 4) as usize];

    // Note: DIB BMP rows are stored bottom-up (y=0 is bottom row).
    for y_bottom in 0..h {
        let y = (h - 1) - y_bottom;
        for x in 0..w {
            let idx = ((y_bottom * w + x) * 4) as usize;
            let dx = (x as f32 - 15.5).abs();
            let dy = (y as f32 - 15.5).abs();

            // Rounded square background (#2563EB -> R=37, G=99, B=235)
            let inside_box = dx <= 13.5 && dy <= 13.5 && !(dx > 10.5 && dy > 10.5 && ((dx - 10.5).powi(2) + (dy - 10.5).powi(2)) > 9.0);
            if inside_box {
                // White speech-bubble / sync lightning glyph in center
                let in_bubble = (x >= 8 && x <= 23 && y >= 9 && y <= 19)
                    || (x >= 10 && x <= 14 && y >= 20 && y <= 22 && (x - 10) <= (22 - y) * 2);
                let in_dots = y >= 13 && y <= 15 && ((x >= 11 && x <= 12) || (x >= 15 && x <= 16) || (x >= 19 && x <= 20));

                if in_bubble && !in_dots {
                    pixels[idx] = 255;     // B
                    pixels[idx + 1] = 255; // G
                    pixels[idx + 2] = 255; // R
                    pixels[idx + 3] = 255; // A
                } else {
                    pixels[idx] = 235;     // B
                    pixels[idx + 1] = 99;  // G
                    pixels[idx + 2] = 37;  // R
                    pixels[idx + 3] = 255; // A
                }
            }
        }
    }

    // AND mask (1 bit per pixel, padded to 4-byte rows => 4 bytes per row * 32 rows = 128 bytes)
    let and_mask = vec![0u8; 128];
    let dib_header_size: u32 = 40;
    let image_bytes_len = dib_header_size + (pixels.len() as u32) + (and_mask.len() as u32);

    let mut ico = Vec::with_capacity((22 + image_bytes_len) as usize);
    // ICONDIR
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = 1 (ICO)
    ico.extend_from_slice(&1u16.to_le_bytes()); // count = 1

    // ICONDIRENTRY
    ico.push(w as u8);
    ico.push(h as u8);
    ico.push(0); // palette
    ico.push(0); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes());  // color planes
    ico.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
    ico.extend_from_slice(&image_bytes_len.to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes()); // offset

    // BITMAPINFOHEADER (height is 2*h for XOR + AND masks)
    ico.extend_from_slice(&dib_header_size.to_le_bytes());
    ico.extend_from_slice(&(w as i32).to_le_bytes());
    ico.extend_from_slice(&((h * 2) as i32).to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());  // planes
    ico.extend_from_slice(&32u16.to_le_bytes()); // bpp
    ico.extend_from_slice(&0u32.to_le_bytes());  // BI_RGB
    ico.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
    ico.extend_from_slice(&0i32.to_le_bytes());
    ico.extend_from_slice(&0i32.to_le_bytes());
    ico.extend_from_slice(&0u32.to_le_bytes());
    ico.extend_from_slice(&0u32.to_le_bytes());

    ico.extend_from_slice(&pixels);
    ico.extend_from_slice(&and_mask);

    let _ = fs::write(ico_path, ico);
}

fn main() {
    ensure_windows_ico(Path::new("icons/icon.ico"));
    // Also ensure ../dist exists so cargo test / check works even before npm run build
    let dist = Path::new("../dist");
    if !dist.exists() {
        let _ = fs::create_dir_all(dist);
        let _ = fs::write(dist.join("index.html"), "<!doctype html><html><body></body></html>");
    }
    tauri_build::build()
}
