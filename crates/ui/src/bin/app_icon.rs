//! Writes the app icon (the same drawing as the tray icon) as a macOS `.iconset` folder; the
//! packaging script turns it into `AppIcon.icns` with `iconutil`:
//!   cargo run --release -p uulan-ui --features icon-export --bin app-icon -- OUT.iconset
//! Given a `.png` instead, it writes the iOS app's: 1024 points, filled to the edges and without
//! transparency, since iOS rounds the corners itself:
//!   … --bin app-icon -- mobile/ios/Sources/Assets.xcassets/AppIcon.appiconset/AppIcon.png

use image::{imageops, RgbaImage};

fn main() {
    let out = std::path::PathBuf::from(std::env::args().nth(1).expect("usage: app-icon OUT.iconset | OUT.png"));
    if out.extension().is_some_and(|e| e == "png") {
        let art = RgbaImage::from_raw(1024, 1024, uulan_ui::app_icon_rgba(1024, false)).unwrap();
        // (The corners are blue too, only transparent.)
        image::DynamicImage::ImageRgba8(art).into_rgb8().save(&out).expect("write png");
        return;
    }
    std::fs::create_dir_all(&out).expect("create the output folder");
    for base in [16u32, 32, 128, 256, 512] {
        for scale in [1u32, 2] {
            let size = base * scale;
            // macOS icon grid: the rounded square is 824 of 1024 points, centered.
            let inner = ((size as f32) * 824.0 / 1024.0).round() as u32;
            let art = RgbaImage::from_raw(inner, inner, uulan_ui::app_icon_rgba(inner, false)).unwrap();
            let mut img = RgbaImage::new(size, size);
            let off = ((size - inner) / 2) as i64;
            imageops::overlay(&mut img, &art, off, off);
            let name = if scale == 1 { format!("icon_{base}x{base}.png") } else { format!("icon_{base}x{base}@2x.png") };
            img.save(out.join(&name)).expect("write png");
        }
    }
}
