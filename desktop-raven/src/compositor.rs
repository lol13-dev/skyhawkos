use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::terminal::RavenTerminal;
use crate::theme_raven::Rgb;
use crate::topbar::{self, TopbarState, TOPBAR_HEIGHT};
use crate::Canvas;

const TITLEBAR_H: usize = 26;
const MIN_BTN_W: usize = 16;
const MIN_BTN_H: usize = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowId {
    Diagnostics = 0,
    Terminal = 1,
    Prexure = 2,
    Files = 3,
}

impl WindowId {
    #[inline]
    const fn idx(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositorAction {
    None,
    Redraw,
    SetPrexureProfile(u8),
    LaunchFile(u8, usize),
}

pub struct DiagnosticsInfo<'a> {
    pub screen_w: usize,
    pub screen_h: usize,
    pub bpp: u16,
    pub usable_ram_mb: u64,
    pub hhdm_offset: u64,
    pub cpu_vendor: &'a str,
    pub cpu_family: u32,
    pub cpu_model: u32,
    pub cpu_stepping: u32,
    pub is_hypervisor: bool,
    pub prexure_active: bool,
    pub prexure_profile: &'a str,
    pub prexure_pl1_mw: u32,
    pub prexure_pl2_mw: u32,
    pub prexure_rapl_rc: i32,
    pub prexure_uv_mv: i16,
    pub prexure_uv_rc: i32,
    pub idt_ok: bool,
    pub heap_size_kb: usize,
    pub heap_ok: bool,
    pub free_frames: usize,
    pub smc_present: bool,
    pub smc_pstr_mw: u32,
    pub smc_fan_rpm: u16,
    pub win32_ready: bool,
    pub win32_relocs: usize,
    pub win32_imports: usize,
}

#[derive(Clone)]
pub struct FileEntryInfo {
    pub name: String,
    pub size: usize,
    pub is_exe: bool,
}

pub struct FilesPanelInfo {
    pub disk_mounted: bool,
    pub disk_label: String,
    pub disk_free_kb: u64,
    pub disk_total_kb: u64,
    pub initrd_files: Vec<FileEntryInfo>,
    pub disk_files: Vec<FileEntryInfo>,
}

pub struct PrexurePanelInfo<'a> {
    pub profile: &'a str,
    pub active: bool,
    pub system_mw: u32,
    pub battery_tenths_hours: u32,
    pub pl1_mw: u32,
    pub pl2_mw: u32,
    pub core_uv_mv: i16,
    pub hwp_active: bool,
    pub hwp_epp: u8,
    pub smc_present: bool,
    pub daemon_ticks: u64,
    pub apic_ticks: u64,
    pub preemptions: u64,
}

#[derive(Clone, Copy)]
struct WindowRect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    visible: bool,
}

impl WindowRect {
    fn contains(&self, px: usize, py: usize) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    fn in_minimize_button(&self, px: usize, py: usize) -> bool {
        let bx = self.x + self.w.saturating_sub(24);
        let by = self.y + 6;
        px >= bx && px < bx + MIN_BTN_W && py >= by && py < by + MIN_BTN_H
    }

    fn in_titlebar(&self, px: usize, py: usize) -> bool {
        self.contains(px, py) && py < self.y + TITLEBAR_H
    }
}

pub struct Compositor {
    scr_w: usize,
    scr_h: usize,
    windows: [WindowRect; 4],
    z_order: [WindowId; 4],
    files_tab: u8,
    dragging: Option<(WindowId, usize, usize)>,
    prev_left: bool,
}

impl Compositor {
    pub fn new(scr_w: usize, scr_h: usize, term: &mut RavenTerminal) -> Self {
        let (tx, ty, tw, th) = term.rect();
        let diag_w = 668usize.min(scr_w.saturating_sub(64));
        let diag_h = 342usize.min(scr_h.saturating_sub(TOPBAR_HEIGHT + 40));
        let prex_w = 486usize.min(scr_w.saturating_sub(64));
        let prex_h = 264usize;
        let prex_x = scr_w.saturating_sub(prex_w + 36).max(60);
        let files_w = 436usize.min(scr_w.saturating_sub(64));
        let files_h = 266usize;
        let files_x = scr_w.saturating_sub(files_w + 36).max(60);
        let files_y = (54 + prex_h + 16).min(scr_h.saturating_sub(files_h + 16));

        let windows = [
            WindowRect {
                x: 48,
                y: 54,
                w: diag_w,
                h: diag_h,
                visible: true,
            },
            WindowRect {
                x: tx,
                y: ty,
                w: tw,
                h: th,
                visible: true,
            },
            WindowRect {
                x: prex_x,
                y: 54,
                w: prex_w,
                h: prex_h,
                visible: true,
            },
            WindowRect {
                x: files_x,
                y: files_y,
                w: files_w,
                h: files_h,
                visible: true,
            },
        ];

        Self {
            scr_w,
            scr_h,
            windows,
            z_order: [
                WindowId::Diagnostics,
                WindowId::Files,
                WindowId::Prexure,
                WindowId::Terminal,
            ],
            files_tab: 0,
            dragging: None,
            prev_left: false,
        }
    }

    pub fn is_visible(&self, id: WindowId) -> bool {
        self.windows[id.idx()].visible
    }

    pub fn focused(&self) -> Option<WindowId> {
        for &id in self.z_order.iter().rev() {
            if self.windows[id.idx()].visible {
                return Some(id);
            }
        }
        None
    }

    pub fn is_terminal_on_top(&self) -> bool {
        self.windows[WindowId::Terminal.idx()].visible && self.focused() == Some(WindowId::Terminal)
    }

    pub fn focus(&mut self, id: WindowId) {
        self.windows[id.idx()].visible = true;
        if let Some(pos) = self.z_order.iter().position(|&w| w == id) {
            for i in pos..3 {
                self.z_order[i] = self.z_order[i + 1];
            }
            self.z_order[3] = id;
        }
    }

    pub fn focus_terminal(&mut self) {
        self.focus(WindowId::Terminal);
    }

    fn files_tab_rect(win: &WindowRect, tab: usize) -> (usize, usize, usize, usize) {
        let pad = 14usize;
        let gap = 8usize;
        let tw = (win.w.saturating_sub(pad * 2 + gap)) / 2;
        let th = 22usize;
        let tx = win.x + pad + tab * (tw + gap);
        let ty = win.y + TITLEBAR_H + 10;
        (tx, ty, tw, th)
    }

    fn files_row_rect(win: &WindowRect, row: usize) -> (usize, usize, usize, usize) {
        let rx = win.x + 14;
        let ry = win.y + TITLEBAR_H + 58 + row * 22;
        let rw = win.w.saturating_sub(28);
        let rh = 20usize;
        (rx, ry, rw, rh)
    }

    fn prexure_btn_rect(win: &WindowRect, idx: usize) -> (usize, usize, usize, usize) {
        let pad = 16usize;
        let gap = 10usize;
        let bw = (win.w.saturating_sub(pad * 2 + gap * 2)) / 3;
        let bh = 26usize;
        let bx = win.x + pad + idx * (bw + gap);
        let by = win.y + win.h.saturating_sub(42);
        (bx, by, bw, bh)
    }

    pub fn handle_mouse(
        &mut self,
        x: usize,
        y: usize,
        left_down: bool,
        term: &mut RavenTerminal,
    ) -> CompositorAction {
        let pressed = left_down && !self.prev_left;
        let released = !left_down && self.prev_left;
        self.prev_left = left_down;

        if released {
            self.dragging = None;
            return CompositorAction::None;
        }

        if pressed {
            if y < TOPBAR_HEIGHT {
                if let Some(id) = topbar::hit_test_pill(x, y) {
                    if self.windows[id.idx()].visible && self.focused() == Some(id) {
                        self.windows[id.idx()].visible = false;
                    } else {
                        self.focus(id);
                    }
                    return CompositorAction::Redraw;
                }
                return CompositorAction::None;
            }

            let order = self.z_order;
            for &id in order.iter().rev() {
                let win = self.windows[id.idx()];
                if !win.visible || !win.contains(x, y) {
                    continue;
                }
                let was_focused = self.focused() == Some(id);
                self.focus(id);

                if win.in_minimize_button(x, y) {
                    self.windows[id.idx()].visible = false;
                    return CompositorAction::Redraw;
                }
                if win.in_titlebar(x, y) {
                    self.dragging = Some((id, x.saturating_sub(win.x), y.saturating_sub(win.y)));
                    return CompositorAction::Redraw;
                }
                if id == WindowId::Prexure {
                    for btn_idx in 0..3usize {
                        let (bx, by, bw, bh) = Self::prexure_btn_rect(&win, btn_idx);
                        if x >= bx && x < bx + bw && y >= by && y < by + bh {
                            return CompositorAction::SetPrexureProfile(btn_idx as u8);
                        }
                    }
                }
                if id == WindowId::Files {
                    for tab_idx in 0..2usize {
                        let (tx, ty, tw, th) = Self::files_tab_rect(&win, tab_idx);
                        if x >= tx && x < tx + tw && y >= ty && y < ty + th {
                            self.files_tab = tab_idx as u8;
                            return CompositorAction::Redraw;
                        }
                    }
                    for row_idx in 0..8usize {
                        let (rx, ry, rw, rh) = Self::files_row_rect(&win, row_idx);
                        if x >= rx && x < rx + rw && y >= ry && y < ry + rh {
                            return CompositorAction::LaunchFile(self.files_tab, row_idx);
                        }
                    }
                }
                return if was_focused {
                    CompositorAction::None
                } else {
                    CompositorAction::Redraw
                };
            }
            return CompositorAction::None;
        }

        if left_down {
            if let Some((id, ox, oy)) = self.dragging {
                let win = &mut self.windows[id.idx()];
                let max_x = self.scr_w.saturating_sub(win.w);
                let max_y = self.scr_h.saturating_sub(TITLEBAR_H + 8);
                let nx = x.saturating_sub(ox).min(max_x);
                let ny = y.saturating_sub(oy).max(TOPBAR_HEIGHT).min(max_y);
                if nx != win.x || ny != win.y {
                    win.x = nx;
                    win.y = ny;
                    if id == WindowId::Terminal {
                        term.set_pos(nx, ny);
                    }
                    return CompositorAction::Redraw;
                }
            }
        }
        CompositorAction::None
    }

    pub fn topbar_state<'a>(
        &self,
        profile: &'a str,
        system_mw: u32,
        battery_tenths_hours: u32,
        uptime_secs: u64,
    ) -> TopbarState<'a> {
        TopbarState {
            profile,
            system_mw,
            battery_tenths_hours,
            uptime_secs,
            diag_open: self.is_visible(WindowId::Diagnostics),
            term_open: self.is_visible(WindowId::Terminal),
            prex_open: self.is_visible(WindowId::Prexure),
            files_open: self.is_visible(WindowId::Files),
            focused: self.focused(),
        }
    }

    pub fn compose(
        &self,
        canvas: &mut Canvas,
        diag: &DiagnosticsInfo<'_>,
        prex: &PrexurePanelInfo<'_>,
        files: &FilesPanelInfo,
        term: &RavenTerminal,
        uptime_secs: u64,
    ) {
        canvas.clear_to_wallpaper();
        let top_focus = self.focused();
        for &id in &self.z_order {
            let win = self.windows[id.idx()];
            if !win.visible {
                continue;
            }
            let focused = top_focus == Some(id);
            match id {
                WindowId::Diagnostics => draw_diagnostics_window(canvas, &win, diag, focused),
                WindowId::Terminal => term.render_window(canvas, focused),
                WindowId::Prexure => draw_prexure_window(canvas, &win, prex, focused),
                WindowId::Files => draw_files_window(canvas, &win, files, self.files_tab, focused),
            }
        }
        let tb = self.topbar_state(
            prex.profile,
            prex.system_mw,
            prex.battery_tenths_hours,
            uptime_secs,
        );
        topbar::render(canvas, &tb);
        canvas.present();
    }
}

fn draw_window_chrome(canvas: &mut Canvas, win: &WindowRect, title: &str, focused: bool) {
    let border = if focused {
        Rgb::BORDER_GLOW
    } else {
        Rgb::BORDER
    };
    let title_col = if focused {
        Rgb::SKY_BLUE
    } else {
        Rgb::TEXT_MUTED
    };
    canvas.fill_rect(win.x, win.y, win.w, win.h, Rgb::PANEL_BG);
    canvas.draw_rect_outline(win.x, win.y, win.w, win.h, border);
    canvas.fill_rect(
        win.x + 1,
        win.y + 1,
        win.w - 2,
        TITLEBAR_H - 1,
        Rgb::TITLEBAR_BG,
    );
    canvas.fill_rect(win.x + 1, win.y + TITLEBAR_H, win.w - 2, 1, border);
    canvas.draw_raven_icon(win.x + 10, win.y + 9, 1, title_col);
    canvas.draw_text(win.x + 26, win.y + 9, title, 1, title_col);
    let bx = win.x + win.w - 24;
    let by = win.y + 6;
    canvas.fill_rect(bx, by, MIN_BTN_W, MIN_BTN_H, Rgb::PANEL_BG);
    canvas.draw_rect_outline(bx, by, MIN_BTN_W, MIN_BTN_H, border);
    canvas.fill_rect(bx + 4, by + 9, 8, 2, title_col);
}

fn draw_diagnostics_window(
    canvas: &mut Canvas,
    win: &WindowRect,
    d: &DiagnosticsInfo<'_>,
    focused: bool,
) {
    draw_window_chrome(
        canvas,
        win,
        "SKYHAWKOS B001 // BETA HARDWARE & WIN32 DIAG",
        focused,
    );
    let lx = win.x + 18;
    let mut y = win.y + TITLEBAR_H + 16;

    canvas.draw_text(
        lx,
        y,
        "ARCHITECT : Spencer (Co-dev: Gemini 4 Helium & Neon)",
        1,
        Rgb::TEXT_MAIN,
    );
    y += 22;
    canvas.draw_text(
        lx,
        y,
        &format!(
            "GOP VIDEO : {}x{} ({} bpp)  |  USABLE RAM: {} MB",
            d.screen_w, d.screen_h, d.bpp, d.usable_ram_mb
        ),
        1,
        Rgb::TEXT_MAIN,
    );
    y += 22;
    canvas.draw_text(
        lx,
        y,
        &format!("LIMINE HHDM: 0x{:016X}  [LONG MODE 64-BIT]", d.hhdm_offset),
        1,
        Rgb::TEXT_MUTED,
    );
    y += 22;
    canvas.draw_text(
        lx,
        y,
        &format!(
            "CPU PROBE : {} (Fam {} Mod {} Step {}) {}",
            d.cpu_vendor,
            d.cpu_family,
            d.cpu_model,
            d.cpu_stepping,
            if d.is_hypervisor {
                "[HYPERVISOR]"
            } else {
                "[BARE METAL]"
            }
        ),
        1,
        Rgb::TEXT_MAIN,
    );
    y += 22;
    let (prex_line, prex_col) = if d.prexure_active {
        (
            format!(
                "PREXURE   : ACTIVE [{}] PL1={}mW PL2={}mW",
                d.prexure_profile, d.prexure_pl1_mw, d.prexure_pl2_mw
            ),
            Rgb::EMERALD,
        )
    } else {
        (
            format!(
                "PREXURE   : STANDBY [{}] (VM / non-Intel; rc={})",
                d.prexure_profile, d.prexure_rapl_rc
            ),
            Rgb::AMBER,
        )
    };
    canvas.draw_text(lx, y, &prex_line, 1, prex_col);
    y += 22;
    let uv_line = if d.prexure_uv_rc == 0 {
        format!(
            "MSR 0x150 : VoltageShift ACTIVE (Core UV={}mV)",
            d.prexure_uv_mv
        )
    } else {
        format!(
            "MSR 0x150 : VoltageShift Ready (guarded in VM; rc={})",
            d.prexure_uv_rc
        )
    };
    canvas.draw_text(lx, y, &uv_line, 1, Rgb::TEXT_MUTED);
    y += 20;
    canvas.fill_rect(lx, y, win.w.saturating_sub(36), 1, Rgb::BORDER);
    y += 14;
    canvas.draw_text(
        lx,
        y,
        "STATUS    : 90% Rust #![no_std] + 10% C++23 Shim ONLINE",
        1,
        Rgb::EMERALD,
    );
    y += 22;
    canvas.draw_text(
        lx,
        y,
        &format!(
            "ARCH CORE : GDT + TSS(IST1) + IDT [{}]",
            if d.idt_ok { "INT3 OK" } else { "FAILED" }
        ),
        1,
        if d.idt_ok { Rgb::SKY_BLUE } else { Rgb::AMBER },
    );
    y += 22;
    canvas.draw_text(
        lx,
        y,
        &format!(
            "VMM / HEAP: 4-Lvl Paging + {} KiB Heap [{}] ({} free frames)",
            d.heap_size_kb,
            if d.heap_ok { "ALLOC OK" } else { "OFFLINE" },
            d.free_frames
        ),
        1,
        if d.heap_ok { Rgb::EMERALD } else { Rgb::AMBER },
    );
    y += 22;
    let smc_line = if d.smc_present {
        format!(
            "APPLESMC  : LIVE (PSTR={}mW  FAN={}RPM)",
            d.smc_pstr_mw, d.smc_fan_rpm
        )
    } else {
        format!(
            "APPLESMC  : NOT PRESENT (0x300/0x304) -> {} Ready",
            d.prexure_profile
        )
    };
    canvas.draw_text(
        lx,
        y,
        &smc_line,
        1,
        if d.smc_present {
            Rgb::EMERALD
        } else {
            Rgb::TEXT_MUTED
        },
    );
    y += 22;
    let win32_line = if d.win32_ready {
        format!(
            "WIN32 ABI : PE32+ (.exe) [CPL=3 CR3]  reloc={}  IAT={}  leaked=0",
            d.win32_relocs, d.win32_imports
        )
    } else {
        "WIN32 ABI : PE32+ (.exe) [OFFLINE]".into()
    };
    canvas.draw_text(
        lx,
        y,
        &win32_line,
        1,
        if d.win32_ready {
            Rgb::EMERALD
        } else {
            Rgb::AMBER
        },
    );
}

fn draw_prexure_window(
    canvas: &mut Canvas,
    win: &WindowRect,
    p: &PrexurePanelInfo<'_>,
    focused: bool,
) {
    draw_window_chrome(
        canvas,
        win,
        "PREXURE SILICON GOVERNOR // LIVE MONITOR",
        focused,
    );
    let lx = win.x + 16;
    let mut y = win.y + TITLEBAR_H + 14;
    let w_whole = p.system_mw / 1_000;
    let w_tenth = (p.system_mw % 1_000) / 100;
    let b_whole = p.battery_tenths_hours / 10;
    let b_tenth = p.battery_tenths_hours % 10;
    canvas.draw_text(
        lx,
        y,
        &format!(
            "POWER DRAW: {}.{}W  |  EST BATTERY: ~{}.{}h  (76Wh)",
            w_whole, w_tenth, b_whole, b_tenth
        ),
        1,
        if p.system_mw <= 9_000 {
            Rgb::EMERALD
        } else {
            Rgb::AMBER
        },
    );
    y += 20;

    let bar_w = win.w.saturating_sub(32);
    let bar_h = 14usize;
    canvas.fill_rect(lx, y, bar_w, bar_h, Rgb::OBSIDIAN);
    canvas.draw_rect_outline(lx, y, bar_w, bar_h, Rgb::BORDER);
    let clamped_mw = p.system_mw.min(35_000) as usize;
    let fill_w = (bar_w.saturating_sub(2) * clamped_mw) / 35_000;
    let bar_col = if p.system_mw <= 9_000 {
        Rgb::EMERALD
    } else if p.system_mw <= 16_000 {
        Rgb::SKY_BLUE
    } else {
        Rgb::AMBER
    };
    if fill_w > 0 {
        canvas.fill_rect(lx + 1, y + 1, fill_w, bar_h - 2, bar_col);
    }
    let target_x = lx + 1 + (bar_w.saturating_sub(2) * 8_500) / 35_000;
    canvas.fill_rect(target_x, y.saturating_sub(2), 2, bar_h + 4, Rgb::TEXT_MAIN);
    y += 26;

    canvas.draw_text(
        lx,
        y,
        &format!(
            "PROFILE   : {}  ({})  |  SMC: {}",
            p.profile,
            if p.active { "HW ACTIVE" } else { "VM STANDBY" },
            if p.smc_present { "LIVE" } else { "SIM" }
        ),
        1,
        Rgb::TEXT_MAIN,
    );
    y += 20;
    canvas.draw_text(
        lx,
        y,
        &format!(
            "RAPL LIMIT: PL1={}mW  PL2={}mW  |  UV={}mV",
            p.pl1_mw, p.pl2_mw, p.core_uv_mv
        ),
        1,
        Rgb::TEXT_MUTED,
    );
    y += 20;
    canvas.draw_text(
        lx,
        y,
        &format!(
            "INTEL HWP : {} (EPP=0x{:02X})  |  prexure-d: {} ticks",
            if p.hwp_active { "ON" } else { "OFF" },
            p.hwp_epp,
            p.daemon_ticks
        ),
        1,
        Rgb::TEXT_MUTED,
    );
    y += 20;
    canvas.draw_text(
        lx,
        y,
        &format!(
            "LAPIC 100Hz: {} ticks  |  Preemptions: {}",
            p.apic_ticks, p.preemptions
        ),
        1,
        Rgb::SKY_BLUE,
    );
    y += 24;
    canvas.draw_text(lx, y, "CLICK PROFILE TO SWITCH LIVE:", 1, Rgb::TEXT_MUTED);

    const LABELS: [(&str, &str); 3] = [
        ("ECO-8.5W", "ECO-8.5W"),
        ("BALANCED", "BALANCED"),
        ("PERF", "PERF"),
    ];
    for (idx, &(match_name, label)) in LABELS.iter().enumerate() {
        let (bx, by, bw, bh) = Compositor::prexure_btn_rect(win, idx);
        let selected = p.profile == match_name;
        let (bg, border, text_col) = if selected {
            (Rgb::TITLEBAR_BG, Rgb::EMERALD, Rgb::EMERALD)
        } else {
            (Rgb::OBSIDIAN, Rgb::BORDER, Rgb::TEXT_MAIN)
        };
        canvas.fill_rect(bx, by, bw, bh, bg);
        canvas.draw_rect_outline(bx, by, bw, bh, border);
        let tx = bx + (bw.saturating_sub(label.len() * 6)) / 2;
        canvas.draw_text(tx, by + 10, label, 1, text_col);
    }
}

fn draw_files_window(
    canvas: &mut Canvas,
    win: &WindowRect,
    f: &FilesPanelInfo,
    active_tab: u8,
    focused: bool,
) {
    draw_window_chrome(canvas, win, "RAVEN FILES // CLICK .EXE TO LAUNCH", focused);

    let tab_labels = [
        format!("/initrd ({})", f.initrd_files.len()),
        if f.disk_mounted {
            format!("/disk FAT32 ({})", f.disk_files.len())
        } else {
            String::from("/disk (OFFLINE)")
        },
    ];
    for (idx, label) in tab_labels.iter().enumerate() {
        let (tx, ty, tw, th) = Compositor::files_tab_rect(win, idx);
        let selected = active_tab as usize == idx;
        let (bg, border, col) = if selected {
            (Rgb::TITLEBAR_BG, Rgb::SKY_BLUE, Rgb::SKY_BLUE)
        } else {
            (Rgb::OBSIDIAN, Rgb::BORDER, Rgb::TEXT_MUTED)
        };
        canvas.fill_rect(tx, ty, tw, th, bg);
        canvas.draw_rect_outline(tx, ty, tw, th, border);
        let lx = tx + (tw.saturating_sub(label.len() * 6)) / 2;
        canvas.draw_text(lx, ty + 8, label, 1, col);
    }

    let info_y = win.y + TITLEBAR_H + 40;
    if active_tab == 0 {
        canvas.draw_text(
            win.x + 14,
            info_y,
            "USTAR RAM VFS (read-only) -- click any row:",
            1,
            Rgb::TEXT_MUTED,
        );
    } else if f.disk_mounted {
        canvas.draw_text(
            win.x + 14,
            info_y,
            &format!(
                "FAT32 '{}' ({}/{} KiB free) -- click row:",
                f.disk_label, f.disk_free_kb, f.disk_total_kb
            ),
            1,
            Rgb::EMERALD,
        );
    } else {
        canvas.draw_text(
            win.x + 14,
            info_y,
            "No FAT32 volume mounted at /disk.",
            1,
            Rgb::AMBER,
        );
    }

    let list = if active_tab == 0 {
        &f.initrd_files
    } else {
        &f.disk_files
    };

    if list.is_empty() {
        canvas.draw_text(
            win.x + 14,
            win.y + TITLEBAR_H + 64,
            "(no files)",
            1,
            Rgb::TEXT_MUTED,
        );
        return;
    }

    for (row_idx, entry) in list.iter().take(8).enumerate() {
        let (rx, ry, rw, rh) = Compositor::files_row_rect(win, row_idx);
        canvas.fill_rect(rx, ry, rw, rh, Rgb::OBSIDIAN);
        canvas.draw_rect_outline(rx, ry, rw, rh, Rgb::BORDER);

        let (badge, badge_col, action) = if entry.is_exe {
            ("[EXE]", Rgb::EMERALD, "[RUN]")
        } else {
            ("[TXT]", Rgb::SKY_BLUE, "[CAT]")
        };

        canvas.draw_text(rx + 6, ry + 7, badge, 1, badge_col);
        canvas.draw_text(rx + 44, ry + 7, &entry.name, 1, Rgb::TEXT_MAIN);

        let right_str = format!("{:>6}B  {}", entry.size, action);
        let rpx = right_str.len() * 6;
        if rw > rpx + 10 {
            canvas.draw_text(rx + rw - rpx - 6, ry + 7, &right_str, 1, badge_col);
        }
    }
}
