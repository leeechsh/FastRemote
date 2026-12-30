//! Writes the app icon (crates/ui/src/icon.rs) as the icon files of the Mac, Windows, iOS and the
//! web page. Run it on a Mac (`iconutil`) in the repository's root after changing the drawing:
//!   cargo run --release -p uulan-ui --features icon-export --bin app-icon
//! Android has its own copy, as vectors: mobile/android/app/src/main/res/drawable/ic_launcher_*.xml.

use image::{imageops, DynamicImage, ImageFormat, RgbaImage};
use std::path::Path;

fn draw(size: u32) -> RgbaImage {
    RgbaImage::from_raw(size, size, uulan_ui::app_icon_rgba(size, false)).unwrap()
}

fn main() {
    mac(Path::new("client/macos/AppIcon.icns"));
    std::fs::write("installer/uulan.ico", ico(&[16, 24, 32, 48, 64, 256])).expect("write the .ico");
    draw(180).save("crates/web/page/icon.png").expect("write the web page's icon");
    // iOS rounds the corners itself and wants no transparency (they are blue too, only transparent).
    let ios = DynamicImage::ImageRgba8(draw(1024)).into_rgb8();
    ios.save("mobile/ios/Sources/Assets.xcassets/AppIcon.appiconset/AppIcon.png").expect("write the iOS icon");
}

fn mac(out: &Path) {
    let dir = std::env::temp_dir().join(format!("app-icon-{}.iconset", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create a temporary folder");
    for base in [16u32, 32, 128, 256, 512] {
        for scale in [1u32, 2] {
            let size = base * scale;
            // macOS icon grid: the rounded square is 824 of 1024 points, centered.
            let inner = ((size as f32) * 824.0 / 1024.0).round() as u32;
            let mut img = RgbaImage::new(size, size);
            let off = ((size - inner) / 2) as i64;
            imageops::overlay(&mut img, &draw(inner), off, off);
            let name = if scale == 1 { format!("icon_{base}x{base}.png") } else { format!("icon_{base}x{base}@2x.png") };
            img.save(dir.join(&name)).expect("write png");
        }
    }
    let done = std::process::Command::new("iconutil").args(["-c", "icns", "-o"]).arg(out).arg(&dir).status();
    std::fs::remove_dir_all(&dir).ok();
    assert!(done.expect("run iconutil").success(), "iconutil failed");
}

/// Up to 64 px as 32-bit BMP entries (what every part of Windows and NSIS reads), larger as PNG.
fn ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&s| if s > 64 { png(&draw(s)) } else { bmp(&draw(s)) }).collect();
    let mut out = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut at = 6 + 16 * sizes.len();
    for (&size, data) in sizes.iter().zip(&images) {
        // (256 is written as 0.)
        out.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend((at as u32).to_le_bytes());
        at += data.len();
    }
    out.extend(images.concat());
    out
}

fn png(img: &RgbaImage) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png).expect("encode png");
    out.into_inner()
}

fn bmp(img: &RgbaImage) -> Vec<u8> {
    let (w, h) = img.dimensions();
    let mut out = Vec::new();
    // The height counts the mask below the picture too.
    for v in [40, w, h * 2, 1 | 32 << 16, 0, w * h * 4, 0, 0, 0, 0] {
        out.extend(v.to_le_bytes());
    }
    for row in img.rows().rev() {
        out.extend(row.flat_map(|p| [p[2], p[1], p[0], p[3]]));
    }
    // The mask: unused, the picture has its own transparency.
    out.resize(out.len() + (w.div_ceil(32) * 4 * h) as usize, 0);
    out
}
