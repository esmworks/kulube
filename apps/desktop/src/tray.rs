//! The menu bar icon: how many containers run, a way to stop them all, and the way back to the window.

use crate::App;
use rune::{AppHandle, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};

/// The icon's size in pixels: a 22-point menu bar at twice the pixels.
const SIZE: u32 = 36;

/// A small house, drawn as a mask that macOS tints for a light or dark menu bar.
fn icon() -> TrayIcon {
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
    let mut put = |x: i32, y: i32| {
        if (0..SIZE as i32).contains(&x) && (0..SIZE as i32).contains(&y) {
            let at = ((y as u32 * SIZE + x as u32) * 4) as usize;
            // The bounds check above keeps the pixel inside the mask; a pixel that is not is left undrawn.
            if let Some(pixel) = pixels.get_mut(at..at + 4) {
                pixel.copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    };
    let (left, right, eave, ground, peak) = (7, 28, 17, 30, 5);
    for t in 0..3 {
        for x in left..=right {
            put(x, ground - t);
        }
        for y in eave..=ground {
            put(left + t, y);
            put(right - t, y);
        }
    }
    let ridge = (left + right) / 2;
    for step in 0..=(eave - peak) {
        let y = peak + step;
        let reach = step * (ridge - left + 3) / (eave - peak);
        for t in 0..3 {
            put(ridge - reach + t, y);
            put(ridge + reach - t, y);
        }
    }
    for y in 22..=ground {
        for x in 15..=20 {
            put(x, y);
        }
    }
    TrayIcon::rgba(SIZE, SIZE, pixels).template(true)
}

fn menu(running: usize) -> Vec<TrayItem> {
    let count = match running {
        0 => "No containers running".to_string(),
        1 => "1 container running".to_string(),
        n => format!("{n} containers running"),
    };
    vec![
        TrayItem::action("count", count).enabled(false),
        TrayItem::action("stop-all", "Stop all").enabled(running > 0),
        TrayItem::action("open", "Open kulube"),
        TrayItem::action("quit", "Quit"),
    ]
}

/// Puts the icon in the menu bar; `None` where the system has no place for one.
pub fn start(handle: AppHandle<App>) -> Option<Tray> {
    let spec = TraySpec::new("kulube", "kulube", icon()).tooltip("kulube").menu(menu(0));
    let tray = Tray::new(spec, move |event| match event {
        TrayEvent::Activate { .. } => handle.open(),
        TrayEvent::Menu(id) if id == "open" => handle.open(),
        TrayEvent::Menu(id) if id == "stop-all" => handle.update(|s, _| s.stop_all()),
        TrayEvent::Menu(id) if id == "quit" => handle.quit(),
        _ => {}
    });
    tray.ok()
}

/// Says in the menu how many containers run now.
pub fn show_running(tray: &Tray, running: usize) {
    tray.set_menu(menu(running));
}
