use alloc::format;

use crate::theme_raven::Rgb;
use crate::Canvas;

pub const TOPBAR_HEIGHT: usize = 36;

pub struct TopbarState<'a> {
    pub profile: &'a str,
    pub system_mw: u32,
    pub battery_tenths_hours: u32,
    pub uptime_secs: u64,
}

pub fn render(canvas: &mut Canvas, state: &TopbarState<'_>) {
    let w = canvas.width();
    canvas.fill_rect(0, 0, w, TOPBAR_HEIGHT, Rgb::TOPBAR_BG);
    canvas.fill_rect(0, TOPBAR_HEIGHT - 1, w, 1, Rgb::BORDER);

    // Left: Raven emblem + brand title
    canvas.draw_raven_icon(14, 10, 2, Rgb::SKY_BLUE);
    canvas.draw_text(40, 11, "skyhawkOS A002", 2, Rgb::TEXT_MAIN);
    canvas.draw_text(222, 15, "RAVEN", 1, Rgb::SKY_BLUE);

    // Right: Live PreXure telemetry + ticking HH:MM:SS uptime
    let watts_whole = state.system_mw / 1_000;
    let watts_tenth = (state.system_mw % 1_000) / 100;
    let bat_whole = state.battery_tenths_hours / 10;
    let bat_tenth = state.battery_tenths_hours % 10;

    let hrs = state.uptime_secs / 3_600;
    let mins = (state.uptime_secs % 3_600) / 60;
    let secs = state.uptime_secs % 60;

    let right = format!(
        "PreXure: {}.{}W [{}]  |  BAT: ~{}.{}h  |  UP: {:02}:{:02}:{:02}",
        watts_whole, watts_tenth, state.profile, bat_whole, bat_tenth, hrs, mins, secs
    );

    let text_px = right.len() * 6;
    if w > text_px + 20 {
        canvas.draw_text(w - text_px - 16, 15, &right, 1, Rgb::TEXT_MAIN);
    }
}