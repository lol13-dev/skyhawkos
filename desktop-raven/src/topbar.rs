use alloc::format;

use crate::compositor::WindowId;
use crate::theme_raven::Rgb;
use crate::Canvas;

pub const TOPBAR_HEIGHT: usize = 36;

const PILL_Y: usize = 8;
const PILL_H: usize = 20;
const PILL_W: usize = 54;
const PILL_GAP: usize = 6;
const PILL_START_X: usize = 266;

const PILLS: [(WindowId, &str); 4] = [
    (WindowId::Diagnostics, "DIAG"),
    (WindowId::Terminal, "TERM"),
    (WindowId::Prexure, "PREX"),
    (WindowId::Files, "FILES"),
];

pub struct TopbarState<'a> {
    pub profile: &'a str,
    pub system_mw: u32,
    pub battery_tenths_hours: u32,
    pub uptime_secs: u64,
    pub diag_open: bool,
    pub term_open: bool,
    pub prex_open: bool,
    pub files_open: bool,
    pub focused: Option<WindowId>,
}

pub fn hit_test_pill(x: usize, y: usize) -> Option<WindowId> {
    if y < PILL_Y || y >= PILL_Y + PILL_H {
        return None;
    }
    for (idx, &(id, _)) in PILLS.iter().enumerate() {
        let px = PILL_START_X + idx * (PILL_W + PILL_GAP);
        if x >= px && x < px + PILL_W {
            return Some(id);
        }
    }
    None
}

pub fn render(canvas: &mut Canvas, state: &TopbarState<'_>) {
    let w = canvas.width();
    canvas.fill_rect(0, 0, w, TOPBAR_HEIGHT, Rgb::TOPBAR_BG);
    canvas.fill_rect(0, TOPBAR_HEIGHT - 1, w, 1, Rgb::BORDER);

    // Left: Raven emblem + brand title
    canvas.draw_raven_icon(14, 10, 2, Rgb::SKY_BLUE);
    canvas.draw_text(40, 11, "skyhawkOS B001", 2, Rgb::TEXT_MAIN);
    canvas.draw_text(222, 15, "RAVEN", 1, Rgb::SKY_BLUE);

    for (idx, &(id, label)) in PILLS.iter().enumerate() {
        let px = PILL_START_X + idx * (PILL_W + PILL_GAP);
        let open = match id {
            WindowId::Diagnostics => state.diag_open,
            WindowId::Terminal => state.term_open,
            WindowId::Prexure => state.prex_open,
            WindowId::Files => state.files_open,
        };
        let is_focused = open && state.focused == Some(id);
        let (bg, border, text_col) = if is_focused {
            (Rgb::TITLEBAR_BG, Rgb::BORDER_GLOW, Rgb::SKY_BLUE)
        } else if open {
            (Rgb::PANEL_BG, Rgb::BORDER, Rgb::TEXT_MAIN)
        } else {
            (Rgb::OBSIDIAN, Rgb::BORDER, Rgb::TEXT_MUTED)
        };
        canvas.fill_rect(px, PILL_Y, PILL_W, PILL_H, bg);
        canvas.draw_rect_outline(px, PILL_Y, PILL_W, PILL_H, border);
        let label_x = px + (PILL_W.saturating_sub(label.len() * 6)) / 2;
        canvas.draw_text(label_x, PILL_Y + 7, label, 1, text_col);
    }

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
