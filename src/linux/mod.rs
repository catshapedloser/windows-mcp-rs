//! Linux compile-ready desktop automation backend (`src/linux/`).
//!
//! Preserves the exact frozen 25-tool spoke / 26-tool hub MCP schema on Linux (`x86_64-unknown-linux-gnu`
//! and `aarch64-unknown-linux-gnu`) with:
//! - Warm shell pool (`PowerShell` -> bash/sh), `FileSystem`, `Browser` (Chrome CDP), `Scrape`,
//!   `SiteMemory`, `Batch`, `Wait`, `ReportProblem`, `Clipboard`, `Process`, `Notification`,
//!   `DisplayInventory`
//! - `VisionRing` + SIMD frame diff (`native/diff_simd.cpp`) in `capture.rs`
//! - X11 (`xdotool`) / Wayland (`ydotool`/`wtype`) / `uinput` HID input foundation in `input.rs`
//! - AT-SPI2 / window-list accessibility foundation in `tools.rs`

pub mod capture;
pub mod input;
pub mod overlay;
pub mod tools;
pub mod worker;

/// Detects the active Linux display server (`"wayland"`, `"x11"`, or `"headless"`).
pub fn display_server() -> &'static str {
    if std::env::var("WAYLAND_DISPLAY").map(|v| !v.is_empty()).unwrap_or(false) {
        "wayland"
    } else if std::env::var("DISPLAY").map(|v| !v.is_empty()).unwrap_or(false) {
        "x11"
    } else {
        "headless"
    }
}

/// Returns true if an AT-SPI2 accessibility bus address or session bus is present.
pub fn atspi_available() -> bool {
    std::env::var("AT_SPI_BUS_ADDRESS").map(|v| !v.is_empty()).unwrap_or(false)
        || std::env::var("DBUS_SESSION_BUS_ADDRESS").map(|v| !v.is_empty()).unwrap_or(false)
}
