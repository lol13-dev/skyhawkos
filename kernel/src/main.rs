#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;

mod arch;
mod drivers;
mod fs;
mod power;
mod serial;
mod win32_abi;

use core::fmt::{self, Write};
use core::panic::PanicInfo;
use limine::memory_map::EntryType;
use limine::request::{
    FramebufferRequest, HhdmRequest, MemoryMapRequest, ModuleRequest, RequestsEndMarker,
    RequestsStartMarker, RsdpRequest,
};
use limine::BaseRevision;

// ============================================================================
// Limine Boot Protocol Requests (bound to .limine_requests in linker-x86_64.ld)
// ============================================================================

#[used]
#[link_section = ".requests_start_marker"]
static _START_MARKER: RequestsStartMarker = RequestsStartMarker::new();

#[used]
#[link_section = ".requests"]
static BASE_REVISION: BaseRevision = BaseRevision::new();

#[used]
#[link_section = ".requests"]
static FRAMEBUFFER_REQUEST: FramebufferRequest = FramebufferRequest::new();

#[used]
#[link_section = ".requests"]
static HHDM_REQUEST: HhdmRequest = HhdmRequest::new();

#[used]
#[link_section = ".requests"]
static MEMORY_MAP_REQUEST: MemoryMapRequest = MemoryMapRequest::new();

#[used]
#[link_section = ".requests"]
static MODULE_REQUEST: ModuleRequest = ModuleRequest::new();

#[used]
#[link_section = ".requests"]
static RSDP_REQUEST: RsdpRequest = RsdpRequest::new();

#[used]
#[link_section = ".requests_end_marker"]
static _END_MARKER: RequestsEndMarker = RequestsEndMarker::new();

// ============================================================================
// 10% Freestanding C++23 Hardware Shim FFI (matches ffi_cpp/hardware_shim.hpp)
// ============================================================================

#[allow(dead_code)]
pub mod ffi_cpp {
    pub const SHIM_OK: i32 = 0;
    pub const SHIM_ERR_UNSUPPORTED_CPU: i32 = -1;
    pub const SHIM_ERR_HYPERVISOR_BLOCKED: i32 = -2;
    pub const SHIM_ERR_MSR_LOCKED: i32 = -3;
    pub const SHIM_ERR_OUT_OF_RANGE: i32 = -4;
    pub const SHIM_ERR_MAILBOX_BUSY: i32 = -5;
    pub const SHIM_ERR_NULL_PTR: i32 = -6;

    pub const PLANE_CPU_CORE: u8 = 0;
    pub const PLANE_INTEL_GPU: u8 = 1;
    pub const PLANE_CPU_CACHE: u8 = 2;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct CpuIdentity {
        pub vendor: [u8; 13],
        pub _pad0: [u8; 3],
        pub max_basic_leaf: u32,
        pub family: u32,
        pub model: u32,
        pub stepping: u32,
        pub base_mhz: u32,
        pub max_mhz: u32,
        pub is_intel: u8,
        pub has_msr: u8,
        pub has_hwp: u8,
        pub is_hypervisor: u8,
    }

    impl Default for CpuIdentity {
        fn default() -> Self {
            Self {
                vendor: [0; 13],
                _pad0: [0; 3],
                max_basic_leaf: 0,
                family: 0,
                model: 0,
                stepping: 0,
                base_mhz: 0,
                max_mhz: 0,
                is_intel: 0,
                has_msr: 0,
                has_hwp: 0,
                is_hypervisor: 0,
            }
        }
    }

    impl CpuIdentity {
        pub fn vendor_str(&self) -> &str {
            let len = self.vendor.iter().position(|&b| b == 0).unwrap_or(12);
            core::str::from_utf8(&self.vendor[..len]).unwrap_or("Unknown")
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct RaplStatus {
        pub supported: u8,
        pub locked: u8,
        pub pl1_enabled: u8,
        pub pl1_clamped: u8,
        pub pl2_enabled: u8,
        pub pl2_clamped: u8,
        pub power_unit_shift: u8,
        pub energy_unit_shift: u8,
        pub pl1_mw: u32,
        pub pl2_mw: u32,
        pub tdp_mw: u32,
        pub energy_raw: u32,
    }

    extern "C" {
        pub fn skyhawk_cpu_probe(out: *mut CpuIdentity) -> i32;
        pub fn skyhawk_rdmsr_safe(msr: u32, out_value: *mut u64) -> i32;
        pub fn skyhawk_wrmsr_safe(msr: u32, value: u64) -> i32;
        pub fn skyhawk_rapl_read(out: *mut RaplStatus) -> i32;
        pub fn skyhawk_rapl_clamp(pl1_mw: u32, pl2_mw: u32, enable_clamp: u8) -> i32;
        pub fn skyhawk_oc_read_voltage_mv(plane: u8, out_mv: *mut i16) -> i32;
        pub fn skyhawk_oc_set_voltage_mv(plane: u8, offset_mv: i16) -> i32;
    }
}

// ============================================================================
// Stack-Allocated String Formatter (Zero Heap Allocations for B001 Boot)
// ============================================================================

struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStr<N> {
    const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> Write for StackStr<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let avail = N.saturating_sub(self.len);
        let copy_len = bytes.len().min(avail);
        self.buf[self.len..self.len + copy_len].copy_from_slice(&bytes[..copy_len]);
        self.len += copy_len;
        Ok(())
    }
}

// ============================================================================
// "Raven" GOP Framebuffer Renderer (Sky Blue #38BDF8 -> Obsidian #090D16)
// ============================================================================

#[derive(Clone, Copy)]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

impl Rgb {
    const SKY_BLUE: Self = Self {
        r: 0x38,
        g: 0xBD,
        b: 0xF8,
    }; // #38BDF8
    const OBSIDIAN: Self = Self {
        r: 0x09,
        g: 0x0D,
        b: 0x16,
    }; // #090D16
    const GLASS_DARK: Self = Self {
        r: 0x0B,
        g: 0x11,
        b: 0x1E,
    };
    const TEXT_PRIMARY: Self = Self {
        r: 0xF1,
        g: 0xF5,
        b: 0xF9,
    };
    const TEXT_MUTED: Self = Self {
        r: 0x94,
        g: 0xA3,
        b: 0xB8,
    };
    const EMERALD: Self = Self {
        r: 0x34,
        g: 0xD3,
        b: 0x99,
    };
    const AMBER: Self = Self {
        r: 0xFB,
        g: 0xBF,
        b: 0x24,
    };

    #[inline]
    fn lerp(a: Self, b: Self, num: u32, den: u32) -> Self {
        if den == 0 {
            return a;
        }
        let t = num.min(den);
        let inv = den - t;
        Self {
            r: ((a.r as u32 * inv + b.r as u32 * t) / den) as u8,
            g: ((a.g as u32 * inv + b.g as u32 * t) / den) as u8,
            b: ((a.b as u32 * inv + b.b as u32 * t) / den) as u8,
        }
    }

    #[inline]
    fn blend(bg: Self, fg: Self, alpha: u8) -> Self {
        let a = alpha as u32;
        let inv = 255 - a;
        Self {
            r: ((fg.r as u32 * a + bg.r as u32 * inv) / 255) as u8,
            g: ((fg.g as u32 * a + bg.g as u32 * inv) / 255) as u8,
            b: ((fg.b as u32 * a + bg.b as u32 * inv) / 255) as u8,
        }
    }
}

struct RavenCanvas {
    base: *mut u8,
    width: usize,
    height: usize,
    pitch: usize,
    bpp: usize,
    r_shift: u8,
    g_shift: u8,
    b_shift: u8,
}

impl RavenCanvas {
    fn from_limine(fb: &limine::framebuffer::Framebuffer<'_>) -> Self {
        Self {
            base: fb.addr(),
            width: fb.width() as usize,
            height: fb.height() as usize,
            pitch: fb.pitch() as usize,
            bpp: (fb.bpp() as usize) / 8,
            r_shift: fb.red_mask_shift(),
            g_shift: fb.green_mask_shift(),
            b_shift: fb.blue_mask_shift(),
        }
    }

    #[inline]
    fn pack(&self, c: Rgb) -> u32 {
        ((c.r as u32) << self.r_shift)
            | ((c.g as u32) << self.g_shift)
            | ((c.b as u32) << self.b_shift)
    }

    #[inline]
    fn unpack(&self, raw: u32) -> Rgb {
        Rgb {
            r: ((raw >> self.r_shift) & 0xFF) as u8,
            g: ((raw >> self.g_shift) & 0xFF) as u8,
            b: ((raw >> self.b_shift) & 0xFF) as u8,
        }
    }

    #[inline]
    fn put_pixel(&mut self, x: usize, y: usize, color: Rgb) {
        if x >= self.width || y >= self.height || self.bpp < 3 {
            return;
        }
        let offset = y * self.pitch + x * self.bpp;
        let packed = self.pack(color);
        // SAFETY: (x, y) is bounds-checked against Limine GOP framebuffer dimensions.
        unsafe {
            let ptr = self.base.add(offset);
            if self.bpp == 4 {
                *(ptr as *mut u32) = packed;
            } else {
                ptr.write_volatile((packed & 0xFF) as u8);
                ptr.add(1).write_volatile(((packed >> 8) & 0xFF) as u8);
                ptr.add(2).write_volatile(((packed >> 16) & 0xFF) as u8);
            }
        }
    }

    #[inline]
    fn get_pixel(&self, x: usize, y: usize) -> Rgb {
        if x >= self.width || y >= self.height || self.bpp < 3 {
            return Rgb::OBSIDIAN;
        }
        let offset = y * self.pitch + x * self.bpp;
        // SAFETY: (x, y) is bounds-checked against Limine GOP framebuffer dimensions.
        unsafe {
            let ptr = self.base.add(offset);
            let raw = if self.bpp == 4 {
                *(ptr as *const u32)
            } else {
                (ptr.read_volatile() as u32)
                    | ((ptr.add(1).read_volatile() as u32) << 8)
                    | ((ptr.add(2).read_volatile() as u32) << 16)
            };
            self.unpack(raw)
        }
    }

    #[inline]
    fn blend_pixel(&mut self, x: usize, y: usize, fg: Rgb, alpha: u8) {
        if x >= self.width || y >= self.height {
            return;
        }
        let bg = self.get_pixel(x, y);
        self.put_pixel(x, y, Rgb::blend(bg, fg, alpha));
    }

    fn fill_rect_alpha(&mut self, x: usize, y: usize, w: usize, h: usize, color: Rgb, alpha: u8) {
        let x_end = (x + w).min(self.width);
        let y_end = (y + h).min(self.height);
        for py in y..y_end {
            for px in x..x_end {
                if alpha == 255 {
                    self.put_pixel(px, py, color);
                } else {
                    self.blend_pixel(px, py, color, alpha);
                }
            }
        }
    }

    fn draw_hline(&mut self, x: usize, y: usize, w: usize, color: Rgb, alpha: u8) {
        self.fill_rect_alpha(x, y, w, 1, color, alpha);
    }

    fn draw_rect_border(&mut self, x: usize, y: usize, w: usize, h: usize, color: Rgb, alpha: u8) {
        if w < 2 || h < 2 {
            return;
        }
        self.fill_rect_alpha(x, y, w, 1, color, alpha);
        self.fill_rect_alpha(x, y + h - 1, w, 1, color, alpha);
        self.fill_rect_alpha(x, y + 1, 1, h - 2, color, alpha);
        self.fill_rect_alpha(x + w - 1, y + 1, 1, h - 2, color, alpha);
    }

    /// Render signature Sky Blue (#38BDF8) -> Obsidian Black (#090D16) diagonal gradient wallpaper.
    fn draw_raven_wallpaper(&mut self) {
        let max_diag = (self.width + self.height).max(1) as u32;
        for y in 0..self.height {
            let y_term = (y as u32) * 3;
            for x in 0..self.width {
                // Weighted top-right Sky Blue glow fading smoothly into deep Obsidian Black
                let x_inv = (self.width - 1 - x) as u32;
                let dist = y_term + x_inv;
                let scaled = (dist * 100) / (max_diag * 2);
                // Smooth ease-out curve in integer space
                let t = scaled.min(100);
                let curve = (t * (200 - t)) / 100; // 0..100
                let color = Rgb::lerp(Rgb::SKY_BLUE, Rgb::OBSIDIAN, curve, 100);
                self.put_pixel(x, y, color);
            }
        }
    }

    /// Draw the geometric "Raven" wings/beak silhouette emblem at arbitrary integer scale.
    fn draw_raven_emblem(&mut self, ox: usize, oy: usize, scale: usize, color: Rgb, alpha: u8) {
        // 16x12 geometric Raven wings & crest bitmap (1 = lit pixel)
        const RAVEN_ICON: [u16; 12] = [
            0b0000_0011_1100_0000,
            0b0000_0111_1110_0000,
            0b0000_1111_0111_0000,
            0b0001_1111_1111_1100,
            0b0011_1111_1110_0000,
            0b0111_1111_1100_0000,
            0b1111_1111_1000_0000,
            0b0111_1111_0000_0000,
            0b0011_1110_0000_0000,
            0b0001_1100_1100_0000,
            0b0000_1001_1110_0000,
            0b0000_0011_0011_0000,
        ];

        for (row_idx, &bits) in RAVEN_ICON.iter().enumerate() {
            for col in 0..16usize {
                if (bits & (1u16 << (15 - col))) != 0 {
                    self.fill_rect_alpha(
                        ox + col * scale,
                        oy + row_idx * scale,
                        scale,
                        scale,
                        color,
                        alpha,
                    );
                }
            }
        }
    }

    fn draw_char(&mut self, x: usize, y: usize, ch: char, scale: usize, color: Rgb) {
        let glyph = glyph_5x7(ch);
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..5usize {
                if (bits & (1 << (4 - col))) != 0 {
                    self.fill_rect_alpha(
                        x + col * scale,
                        y + row * scale,
                        scale,
                        scale,
                        color,
                        255,
                    );
                }
            }
        }
    }

    fn draw_text(&mut self, x: usize, y: usize, text: &str, scale: usize, color: Rgb) {
        let advance = 6 * scale;
        let mut cx = x;
        for ch in text.chars() {
            if cx + advance > self.width {
                break;
            }
            self.draw_char(cx, y, ch, scale, color);
            cx += advance;
        }
    }

    fn text_width(text: &str, scale: usize) -> usize {
        text.chars().count() * 6 * scale
    }
}

// ============================================================================
// Compact Built-In 5x7 ASCII Font (Zero External Font Dependencies for B001)
// ============================================================================

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        'a' => [0x00, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F],
        'b' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x1E],
        'c' => [0x00, 0x00, 0x0E, 0x11, 0x10, 0x11, 0x0E],
        'd' => [0x01, 0x01, 0x0F, 0x11, 0x11, 0x11, 0x0F],
        'e' => [0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E],
        'f' => [0x06, 0x09, 0x08, 0x1C, 0x08, 0x08, 0x08],
        'g' => [0x00, 0x00, 0x0F, 0x11, 0x0F, 0x01, 0x0E],
        'h' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x11],
        'i' => [0x04, 0x00, 0x0C, 0x04, 0x04, 0x04, 0x0E],
        'j' => [0x02, 0x00, 0x06, 0x02, 0x02, 0x12, 0x0C],
        'k' => [0x10, 0x10, 0x12, 0x14, 0x18, 0x14, 0x12],
        'l' => [0x0C, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'm' => [0x00, 0x00, 0x1A, 0x15, 0x15, 0x11, 0x11],
        'n' => [0x00, 0x00, 0x1E, 0x11, 0x11, 0x11, 0x11],
        'o' => [0x00, 0x00, 0x0E, 0x11, 0x11, 0x11, 0x0E],
        'p' => [0x00, 0x00, 0x1E, 0x11, 0x1E, 0x10, 0x10],
        'q' => [0x00, 0x00, 0x0F, 0x11, 0x0F, 0x01, 0x01],
        'r' => [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10],
        's' => [0x00, 0x00, 0x0F, 0x10, 0x0E, 0x01, 0x1E],
        't' => [0x08, 0x08, 0x1C, 0x08, 0x08, 0x09, 0x06],
        'u' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0D],
        'v' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'w' => [0x00, 0x00, 0x11, 0x11, 0x15, 0x15, 0x0A],
        'x' => [0x00, 0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11],
        'y' => [0x00, 0x00, 0x11, 0x11, 0x0F, 0x01, 0x0E],
        'z' => [0x00, 0x00, 0x1F, 0x02, 0x04, 0x08, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '~' => [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        ';' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x04, 0x08],
        '>' => [0x10, 0x08, 0x04, 0x02, 0x04, 0x08, 0x10],
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        _ => [0x0E, 0x11, 0x02, 0x04, 0x04, 0x00, 0x04],
    }
}

// ============================================================================
// Boot Telemetry Aggregation & Kernel Entry Point (kmain)
// ============================================================================

struct BootTelemetry {
    hhdm_offset: u64,
    usable_ram_mb: u64,
    idt_verified: bool,
    sec: arch::x86_64::security::SecurityStatus,
    mem: arch::x86_64::memory::MemoryReport,
    cpu: ffi_cpp::CpuIdentity,
    power: power::PowerSnapshot,
    win32: win32_abi::Win32AbiReport,
}

fn collect_telemetry(
    idt_verified: bool,
    sec: arch::x86_64::security::SecurityStatus,
    mem: arch::x86_64::memory::MemoryReport,
    win32: win32_abi::Win32AbiReport,
) -> BootTelemetry {
    let hhdm_offset = HHDM_REQUEST.get_response().map(|r| r.offset()).unwrap_or(0);

    let mut usable_bytes: u64 = 0;
    if let Some(mmap) = MEMORY_MAP_REQUEST.get_response() {
        for entry in mmap.entries() {
            if entry.entry_type == EntryType::USABLE {
                usable_bytes = usable_bytes.saturating_add(entry.length);
            }
        }
    }

    let mut cpu = ffi_cpp::CpuIdentity::default();
    // SAFETY: `cpu` is a valid stack-allocated repr(C) struct.
    unsafe {
        let _ = ffi_cpp::skyhawk_cpu_probe(&mut cpu);
    }

    let power = power::init(&cpu);

    BootTelemetry {
        hhdm_offset,
        usable_ram_mb: usable_bytes / (1024 * 1024),
        idt_verified,
        sec,
        mem,
        cpu,
        power,
        win32,
    }
}

fn render_raven_boot_ui(canvas: &mut RavenCanvas, t: &BootTelemetry) {
    // 1. Signature Sky Blue (#38BDF8) -> Obsidian Black (#090D16) gradient wallpaper
    canvas.draw_raven_wallpaper();

    // 2. Subtle geometric Raven watermark in the lower-right backdrop
    let wm_scale = (canvas.width / 96).clamp(6, 14);
    let wm_w = 16 * wm_scale;
    let wm_h = 12 * wm_scale;
    let wm_x = canvas.width.saturating_sub(wm_w + 48);
    let wm_y = canvas.height.saturating_sub(wm_h + 48);
    canvas.draw_raven_emblem(wm_x, wm_y, wm_scale, Rgb::SKY_BLUE, 28);

    // 3. Top Linux-style glass-dark status bar
    let bar_h = 34usize;
    canvas.fill_rect_alpha(0, 0, canvas.width, bar_h, Rgb::GLASS_DARK, 224);
    canvas.draw_hline(0, bar_h - 1, canvas.width, Rgb::SKY_BLUE, 140);

    // Top-left: Raven icon + OS version branding
    canvas.draw_raven_emblem(14, 10, 1, Rgb::SKY_BLUE, 255);
    canvas.draw_text(38, 10, "skyhawkOS B001", 2, Rgb::TEXT_PRIMARY);
    canvas.draw_text(218, 13, "RAVEN", 1, Rgb::SKY_BLUE);

    // Top-right: Live PreXure wattage, battery estimate, and CPU clock state
    let mut right_bar = StackStr::<128>::new();
    let pstr_tenths_w = t.power.system_mw / 100;
    let batt_tenths_h = t.power.battery_tenths_hours;

    if t.cpu.base_mhz > 0 {
        let _ = write!(
            right_bar,
            "PreXure: {}.{}W  |  BAT: ~{}.{}h  |  CPU: {}MHz{}",
            pstr_tenths_w / 10,
            pstr_tenths_w % 10,
            batt_tenths_h / 10,
            batt_tenths_h % 10,
            t.cpu.base_mhz,
            if t.cpu.has_hwp != 0 { " HWP" } else { "" }
        );
    } else {
        let _ = write!(
            right_bar,
            "PreXure: {}.{}W  |  BAT: ~{}.{}h  |  CPU: {}",
            pstr_tenths_w / 10,
            pstr_tenths_w % 10,
            batt_tenths_h / 10,
            batt_tenths_h % 10,
            if t.cpu.is_hypervisor != 0 {
                "QEMU-VM"
            } else {
                "ACTIVE"
            }
        );
    }

    let r_w = RavenCanvas::text_width(right_bar.as_str(), 1);
    let r_x = canvas.width.saturating_sub(r_w + 18);
    canvas.draw_text(r_x, 13, right_bar.as_str(), 1, Rgb::TEXT_PRIMARY);

    // 4. Glass-dark boot diagnostics card (centered-left)
    let card_w = (canvas.width.saturating_sub(96)).min(680);
    let card_h = 336usize;
    let card_x = 48usize;
    let card_y = bar_h + 44;

    canvas.fill_rect_alpha(card_x, card_y, card_w, card_h, Rgb::GLASS_DARK, 212);
    canvas.draw_rect_border(card_x, card_y, card_w, card_h, Rgb::SKY_BLUE, 150);
    canvas.fill_rect_alpha(card_x + 1, card_y + 1, card_w - 2, 36, Rgb::OBSIDIAN, 230);
    canvas.draw_hline(card_x + 1, card_y + 37, card_w - 2, Rgb::SKY_BLUE, 90);

    // Card header
    canvas.draw_raven_emblem(card_x + 14, card_y + 12, 1, Rgb::SKY_BLUE, 255);
    canvas.draw_text(
        card_x + 38,
        card_y + 12,
        "SKYHAWKOS B001 // BETA HARDWARE & WIN32 DIAG",
        2,
        Rgb::SKY_BLUE,
    );

    // Card body rows
    let mut row_y = card_y + 54;
    let lx = card_x + 20;
    let line_step = 24usize;

    let mut line = StackStr::<96>::new();

    canvas.draw_text(
        lx,
        row_y,
        "ARCHITECT : Spencer (Co-dev: Gemini 4 Helium & Neon)",
        1,
        Rgb::TEXT_PRIMARY,
    );
    row_y += line_step;

    let _ = write!(
        line,
        "GOP VIDEO : {}x{} ({} bpp)  |  USABLE RAM: {} MB",
        canvas.width,
        canvas.height,
        canvas.bpp * 8,
        t.usable_ram_mb
    );
    canvas.draw_text(lx, row_y, line.as_str(), 1, Rgb::TEXT_PRIMARY);
    row_y += line_step;

    line = StackStr::new();
    let _ = write!(
        line,
        "LIMINE HHDM: 0x{:016X}  [LONG MODE 64-BIT]",
        t.hhdm_offset
    );
    canvas.draw_text(lx, row_y, line.as_str(), 1, Rgb::TEXT_MUTED);
    row_y += line_step;

    line = StackStr::new();
    let _ = write!(
        line,
        "CPU PROBE : {} (Fam {} Mod {} Step {}) [{}]",
        t.cpu.vendor_str(),
        t.cpu.family,
        t.cpu.model,
        t.cpu.stepping,
        if t.cpu.is_hypervisor != 0 {
            "HYPERVISOR"
        } else {
            "BARE-METAL"
        }
    );
    canvas.draw_text(lx, row_y, line.as_str(), 1, Rgb::TEXT_PRIMARY);
    row_y += line_step;

    line = StackStr::new();
    let prexure_color = if t.power.prexure.rapl.supported != 0 {
        let _ = write!(
            line,
            "PREXURE   : ACTIVE  PL1={}.{}W  PL2={}.{}W  TDP={}.{}W  (rc={})",
            t.power.prexure.rapl.pl1_mw / 1000,
            (t.power.prexure.rapl.pl1_mw % 1000) / 100,
            t.power.prexure.rapl.pl2_mw / 1000,
            (t.power.prexure.rapl.pl2_mw % 1000) / 100,
            t.power.prexure.rapl.tdp_mw / 1000,
            (t.power.prexure.rapl.tdp_mw % 1000) / 100,
            t.power.prexure.clamp_rc
        );
        Rgb::EMERALD
    } else if t.power.prexure.rapl_rc == ffi_cpp::SHIM_ERR_HYPERVISOR_BLOCKED {
        let _ = write!(
            line,
            "PREXURE   : SAFE-GUARDED (Hypervisor detected; MSR 0x610 skipped)"
        );
        Rgb::AMBER
    } else {
        let _ = write!(
            line,
            "PREXURE   : STANDBY (Non-Intel or locked MSR; rc={})",
            t.power.prexure.rapl_rc
        );
        Rgb::AMBER
    };
    canvas.draw_text(lx, row_y, line.as_str(), 1, prexure_color);
    row_y += line_step;

    line = StackStr::new();
    if t.power.prexure.uv_rc == ffi_cpp::SHIM_OK {
        let _ = write!(
            line,
            "MSR 0x150 : Core Voltage Offset = {} mV",
            t.power.prexure.core_uv_mv
        );
    } else {
        let _ = write!(
            line,
            "MSR 0x150 : VoltageShift Shim Ready (guarded in VM; rc={})",
            t.power.prexure.uv_rc
        );
    }
    canvas.draw_text(lx, row_y, line.as_str(), 1, Rgb::TEXT_MUTED);
    row_y += line_step + 8;

    canvas.draw_hline(lx, row_y - 8, card_w - 40, Rgb::SKY_BLUE, 70);
    canvas.draw_text(
        lx,
        row_y + 4,
        "STATUS    : 90% Rust #![no_std] + 10% C++23 Shim ONLINE",
        1,
        Rgb::EMERALD,
    );
    line = StackStr::new();
    let _ = write!(
        line,
        "ARCH CORE : GDT + TSS(IST1) + IDT [{}]",
        if t.idt_verified { "INT3 OK" } else { "FAILED" }
    );
    canvas.draw_text(
        lx,
        row_y + 26,
        line.as_str(),
        1,
        if t.idt_verified {
            Rgb::SKY_BLUE
        } else {
            Rgb::AMBER
        },
    );
    line = StackStr::new();
    let _ = write!(
        line,
        "VMM / HEAP: 4-Lvl Paging + {} KiB Heap [{}] ({} free frames)",
        t.mem.heap_size_kb,
        if t.mem.heap_verified {
            "ALLOC OK"
        } else {
            "OFFLINE"
        },
        t.mem.free_frames
    );
    canvas.draw_text(
        lx,
        row_y + 48,
        line.as_str(),
        1,
        if t.mem.heap_verified {
            Rgb::EMERALD
        } else {
            Rgb::AMBER
        },
    );
    line = StackStr::new();
    let smc_color = if t.power.smc.present {
        let _ = write!(
            line,
            "APPLESMC  : ONLINE ({} keys) PSTR={}.{}W B0FC={}mAh F0={}RPM",
            t.power.smc.key_count,
            t.power.smc.pstr_mw / 1000,
            (t.power.smc.pstr_mw % 1000) / 100,
            t.power.smc.batt_full_mah,
            t.power.smc.fan0_actual_rpm
        );
        Rgb::EMERALD
    } else {
        let _ = write!(
            line,
            "APPLESMC  : NOT PRESENT (0x300/0x304) -> PreXure {} Ready",
            t.power.prexure.profile
        );
        Rgb::TEXT_MUTED
    };
    canvas.draw_text(lx, row_y + 70, line.as_str(), 1, smc_color);
    line = StackStr::new();
    let win32_color = if t.win32.ready {
        let _ = write!(
            line,
            "WIN32 ABI : PE32+ (.exe) [CPL=3 CR3]  reloc={}  IAT={}  leaked={}",
            t.win32.relocs_applied, t.win32.imports_resolved, t.win32.leaked_frames
        );
        Rgb::EMERALD
    } else {
        let _ = write!(line, "WIN32 ABI : PE32+ (.exe) [OFFLINE]");
        Rgb::AMBER
    };
    canvas.draw_text(lx, row_y + 92, line.as_str(), 1, win32_color);
}

static PREXURE_DAEMON_TICKS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static IDLE_WORKER_TICKS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn prexure_daemon_task(smc_present: u64) -> ! {
    loop {
        PREXURE_DAEMON_TICKS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        if smc_present != 0 {
            let _ = power::applesmc::probe_and_sample();
        }
        arch::x86_64::sched::sleep_ticks(arch::x86_64::pic::PIT_HZ);
    }
}

fn idle_worker_task(_arg: u64) -> ! {
    loop {
        IDLE_WORKER_TICKS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        arch::x86_64::sched::sleep_ticks(10);
    }
}

static PREEMPT_WORKER_PID: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(u32::MAX);
static BURN_STOP_TICK: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static BURN_ITERS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static BURN_DONE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

fn preempt_worker_task(_arg: u64) -> ! {
    loop {
        arch::x86_64::sched::block_current();
        let stop = BURN_STOP_TICK.load(core::sync::atomic::Ordering::Acquire);
        let mut local_iters: u64 = 0;
        while arch::x86_64::apic::ticks() < stop {
            local_iters = local_iters.wrapping_add(1);
            core::hint::spin_loop();
        }
        BURN_ITERS.store(local_iters, core::sync::atomic::Ordering::Release);
        BURN_DONE.store(true, core::sync::atomic::Ordering::Release);
    }
}

fn execute_raven_command(
    cmd: &str,
    term: &mut desktop_raven::terminal::RavenTerminal,
    canvas: Option<&mut desktop_raven::Canvas>,
    telemetry: &mut BootTelemetry,
) -> bool {
    use desktop_raven::theme_raven::Rgb;

    let mut parts = cmd.split_whitespace();
    let head = match parts.next() {
        Some(h) => h,
        None => return false,
    };

    let mut topbar_dirty = false;

    match head {
        "help" | "?" => {
            term.push_line("Available skyhawkOS B001 commands:", Rgb::SKY_BLUE);
            term.push_line(
                "  help                 - Show this command list",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  cpu                  - Display CPUID vendor, family & flags",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  mem                  - Show PMM frames, CR3 & 4 MiB heap stats",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  prexure [eco|bal|perf] - Inspect or switch PreXure profile",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  exe                  - Run live PE32+ (.exe) Win64 ABI test",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  ls [/disk|/initrd]   - List files in /initrd or persistent /disk",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  cat <file>           - Display a text file from /disk or /initrd",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  write <file> <text>  - Write persistent text file to /disk",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  cp <src> <dst>       - Copy file into persistent /disk",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  rm <file>            - Delete file from /disk",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  run <app.exe>        - Launch PE32+ .exe from /disk or /initrd",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  uptime               - Show 100 Hz PIT timer uptime",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  ver                  - Show skyhawkOS B001 build credits",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  sec                  - Show hardware security mitigations",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  preempt              - Test LAPIC hardware preemption on a CPU-hog task",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  ring3 [attack|attack-mem|attack-umip] - Isolated CR3 Ring-3 tests",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  ps                   - Show active kernel tasks & context switches",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  mouse                - Show PS/2 mouse (IRQ12) coordinates & clicks",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  usb                  - Show USB xHCI controller & HID keyboard/mouse devices",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  lspci                - Enumerate PCI/PCIe bus devices & storage controllers",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  acpi                 - Inspect ACPI RSDP/XSDT/MADT/FADT/MCFG tables",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  hwprobe              - Bare-metal MacBook A1707 hardware readiness report",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  smc                  - Live AppleSMC, Intel RAPL & VoltageShift readout",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  hwlog                - Save bare-metal hardware report to /disk/HWLOG.TXT",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  disk [format]        - Show AHCI SATA + FAT32 volume info (or format)",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  nvme [test]          - Show NVMe PCIe SSD info or run DMA persistence test",
                Rgb::TEXT_MAIN,
            );
            term.push_line(
                "  clear                - Clear Raven Terminal output",
                Rgb::TEXT_MAIN,
            );
        }
        "ls" => {
            let scope = parts.next();
            let show_initrd = matches!(scope, None | Some("/initrd") | Some("initrd"));
            let show_disk = matches!(scope, None | Some("/disk") | Some("disk"));
            if !show_initrd && !show_disk {
                term.push_line("Usage: ls [/initrd | /disk]", Rgb::AMBER);
                return false;
            }
            if show_initrd {
                let entries = fs::list();
                term.push_line("Files in /initrd (read-only USTAR):", Rgb::SKY_BLUE);
                if entries.is_empty() {
                    term.push_line("  (empty)", Rgb::TEXT_MUTED);
                } else {
                    for (name, len) in entries {
                        let kind = if name.ends_with(".exe") {
                            "PE32+"
                        } else {
                            "FILE "
                        };
                        term.push_line(
                            &alloc::format!("  [{}]  {:18}  {:>6} bytes", kind, name, len),
                            Rgb::TEXT_MAIN,
                        );
                    }
                }
            }
            if show_disk {
                if let Some(fi) = fs::fat32::info() {
                    let free_kb = fi.free_clusters as u64 * fi.cluster_bytes as u64 / 1024;
                    let total_kb = fi.total_clusters as u64 * fi.cluster_bytes as u64 / 1024;
                    term.push_line(
                        &alloc::format!(
                            "Files in /disk (FAT32 '{}' -- {}/{} KiB free):",
                            fi.label,
                            free_kb,
                            total_kb
                        ),
                        Rgb::EMERALD,
                    );
                    let entries = fs::fat32::list();
                    if entries.is_empty() {
                        term.push_line("  (empty)", Rgb::TEXT_MUTED);
                    } else {
                        for (name, len) in entries {
                            let kind = if name.eq_ignore_ascii_case("WELCOME.TXT") {
                                "FILE "
                            } else if name.to_ascii_lowercase().ends_with(".exe") {
                                "PE32+"
                            } else {
                                "FILE "
                            };
                            term.push_line(
                                &alloc::format!("  [{}]  {:18}  {:>6} bytes", kind, name, len),
                                Rgb::TEXT_MAIN,
                            );
                        }
                    }
                } else {
                    term.push_line("/disk is not mounted (no AHCI FAT32 volume).", Rgb::AMBER);
                }
            }
        }
        "cat" => {
            let Some(target) = parts.next() else {
                term.push_line("Usage: cat <filename>  (e.g. cat README.txt)", Rgb::AMBER);
                return false;
            };
            match fs::read_any(target) {
                Some((_, bytes)) => {
                    if let Ok(text) = core::str::from_utf8(&bytes) {
                        for line in text.lines() {
                            term.push_line(line, Rgb::TEXT_MAIN);
                        }
                    } else {
                        term.push_line(
                            &alloc::format!(
                                "'{}' is a binary file ({} bytes). Use: run {}",
                                target,
                                bytes.len(),
                                target
                            ),
                            Rgb::AMBER,
                        );
                    }
                }
                None => term.push_line(&alloc::format!("File not found: {}", target), Rgb::ROSE),
            }
        }
        "write" => {
            let Some(filename) = parts.next() else {
                term.push_line("Usage: write <file> <text...>", Rgb::AMBER);
                return false;
            };
            let rest: alloc::vec::Vec<&str> = parts.collect();
            if rest.is_empty() {
                term.push_line("Usage: write <file> <text...>", Rgb::AMBER);
                return false;
            }
            let mut body = rest.join(" ");
            body.push('\n');
            match fs::fat32::write(filename, body.as_bytes()) {
                Ok(n) => {
                    serial_println!("[FAT32] Wrote /disk/{} ({} bytes)", filename, n);
                    term.push_line(
                        &alloc::format!(
                            "[OK] Saved {} bytes to /disk/{} (FAT32 persistent)",
                            n,
                            filename
                        ),
                        Rgb::EMERALD,
                    );
                }
                Err(e) => term.push_line(&alloc::format!("[FAIL] {}", e), Rgb::ROSE),
            }
        }
        "cp" => {
            let (Some(src), Some(dst)) = (parts.next(), parts.next()) else {
                term.push_line("Usage: cp <src> <dst>", Rgb::AMBER);
                return false;
            };
            let Some((src_mount, bytes)) = fs::read_any(src) else {
                term.push_line(&alloc::format!("Source file not found: {}", src), Rgb::ROSE);
                return false;
            };
            match fs::fat32::write(dst, &bytes) {
                Ok(n) => {
                    let clean_dst = dst
                        .trim_start_matches('/')
                        .strip_prefix("disk/")
                        .unwrap_or(dst.trim_start_matches('/'));
                    serial_println!(
                        "[FAT32] Copied {}:{} -> /disk/{} ({} bytes)",
                        src_mount,
                        src,
                        clean_dst,
                        n
                    );
                    term.push_line(
                        &alloc::format!(
                            "[OK] Copied {} ({}) -> /disk/{} ({} bytes)",
                            src,
                            src_mount,
                            clean_dst,
                            n
                        ),
                        Rgb::EMERALD,
                    );
                }
                Err(e) => term.push_line(&alloc::format!("[FAIL] {}", e), Rgb::ROSE),
            }
        }
        "rm" => {
            let Some(target) = parts.next() else {
                term.push_line("Usage: rm <file>", Rgb::AMBER);
                return false;
            };
            match fs::fat32::delete(target) {
                Ok(()) => {
                    serial_println!("[FAT32] Deleted /disk/{}", target);
                    term.push_line(
                        &alloc::format!("[OK] Deleted /disk/{} and freed FAT32 clusters", target),
                        Rgb::EMERALD,
                    );
                }
                Err(e) => term.push_line(&alloc::format!("[FAIL] {}", e), Rgb::ROSE),
            }
        }
        "run" => {
            let Some(target) = parts.next() else {
                term.push_line(
                    "Usage: run <app.exe>  (e.g. run interact.exe | run sse_test.exe)",
                    Rgb::AMBER,
                );
                return false;
            };
            let Some((mount, bytes)) = fs::read_any(target) else {
                term.push_line(
                    &alloc::format!("Executable not found in /disk or /initrd: {}", target),
                    Rgb::ROSE,
                );
                return false;
            };

            term.push_line(
                &alloc::format!(
                    "Loading '{}' from {} ({} bytes) into isolated Ring-3 CR3...",
                    target,
                    mount,
                    bytes.len()
                ),
                Rgb::TEXT_MUTED,
            );

            struct LiveTermCtx {
                term: *mut desktop_raven::terminal::RavenTerminal,
                canvas: *mut desktop_raven::Canvas,
            }
            fn live_term_print(ctx: *mut (), text: &str) {
                unsafe {
                    let c = &mut *(ctx as *mut LiveTermCtx);
                    (*c.term).stream_print(text, desktop_raven::theme_raven::Rgb::SKY_BLUE);
                    (*c.term).render_body(&mut *c.canvas);
                    (*c.canvas).present();
                }
            }
            fn live_term_backspace(ctx: *mut ()) {
                unsafe {
                    let c = &mut *(ctx as *mut LiveTermCtx);
                    (*c.term).stream_backspace();
                    (*c.term).render_body(&mut *c.canvas);
                    (*c.canvas).present();
                }
            }

            let mut live_ctx = canvas.map(|c| {
                term.set_app_active(true);
                term.render_body(c);
                c.present();
                LiveTermCtx {
                    term: term as *mut _,
                    canvas: c as *mut _,
                }
            });
            let streamed = if let Some(ctx) = live_ctx.as_mut() {
                win32_abi::syscalls::set_live_console(
                    ctx as *mut LiveTermCtx as *mut (),
                    live_term_print,
                    live_term_backspace,
                );
                true
            } else {
                false
            };

            let run_result = win32_abi::run_pe32_plus(target, &bytes);

            if streamed {
                win32_abi::syscalls::clear_live_console();
                term.set_app_active(false);
            }

            match run_result {
                Ok(res) => {
                    if !streamed {
                        for line in res.stdout.lines() {
                            term.push_line(line, Rgb::SKY_BLUE);
                        }
                    }
                    let leak_col = if res.leaked_frames == 0 {
                        Rgb::EMERALD
                    } else {
                        Rgb::ROSE
                    };
                    if let Some(vec) = res.fault_vector {
                        term.push_line(
                            &alloc::format!(
                                "[BLOCKED] '{}' trapped fault vector {} (CR3=0x{:012X}, leaked={} frames)",
                                target, vec, res.cr3_phys, res.leaked_frames
                            ),
                            Rgb::AMBER,
                        );
                    } else {
                        term.push_line(
                            &alloc::format!(
                                "[PASS] '{}' CPL=3 CR3=0x{:012X} exit={} reloc={} IAT={} (leaked={} frames)",
                                target,
                                res.cr3_phys,
                                res.exit_code,
                                res.relocs_applied,
                                res.imports_resolved,
                                res.leaked_frames
                            ),
                            leak_col,
                        );
                    }
                }
                Err(err) => {
                    term.push_line(
                        &alloc::format!("[FAIL] Could not run '{}': {:?}", target, err),
                        Rgb::ROSE,
                    );
                }
            }
        }
        "cpu" => {
            let vendor_bytes: [u8; 12] = core::array::from_fn(|i| telemetry.cpu.vendor[i] as u8);
            let vendor = core::str::from_utf8(&vendor_bytes).unwrap_or("Unknown");
            term.push_line(
                &alloc::format!(
                    "CPU: {} (Family {}, Model {}, Stepping {})",
                    vendor,
                    telemetry.cpu.family,
                    telemetry.cpu.model,
                    telemetry.cpu.stepping
                ),
                Rgb::EMERALD,
            );
            term.push_line(
                &alloc::format!(
                    "Flags: intel={} msr={} hwp={} hypervisor={} base={}MHz max={}MHz",
                    telemetry.cpu.is_intel,
                    telemetry.cpu.has_msr,
                    telemetry.cpu.has_hwp,
                    telemetry.cpu.is_hypervisor,
                    telemetry.cpu.base_mhz,
                    telemetry.cpu.max_mhz
                ),
                Rgb::TEXT_MAIN,
            );
        }
        "mem" => {
            term.push_line(
                &alloc::format!(
                    "RAM: {} MB usable | HHDM: 0x{:016X} | CR3: 0x{:012X}",
                    telemetry.usable_ram_mb,
                    telemetry.hhdm_offset,
                    telemetry.mem.cr3_phys
                ),
                Rgb::EMERALD,
            );
            term.push_line(
                &alloc::format!(
                    "PMM: {}/{} free 4KiB frames | Heap: {} KiB @ 0x{:016X} [{}]",
                    telemetry.mem.free_frames,
                    telemetry.mem.total_frames,
                    telemetry.mem.heap_size_kb,
                    telemetry.mem.heap_start,
                    if telemetry.mem.heap_verified {
                        "ALLOC OK"
                    } else {
                        "OFFLINE"
                    }
                ),
                Rgb::TEXT_MAIN,
            );
        }
        "prexure" => {
            if let Some(arg) = parts.next() {
                let next = match arg {
                    "eco" | "8.5w" => Some(power::prexure::PrexureProfile::Eco85W),
                    "bal" | "balanced" => Some(power::prexure::PrexureProfile::Balanced),
                    "perf" | "performance" => Some(power::prexure::PrexureProfile::Performance),
                    _ => None,
                };
                if let Some(profile) = next {
                    telemetry.power = power::apply_profile(&telemetry.cpu, profile);
                    topbar_dirty = true;
                    term.push_line(
                        &alloc::format!(
                            "PreXure switched -> {} (PL1={}mW, PL2={}mW, Target={}.{}W, BAT ~{}.{}h)",
                            telemetry.power.prexure.profile,
                            telemetry.power.prexure.active_pl1_mw,
                            telemetry.power.prexure.active_pl2_mw,
                            telemetry.power.system_mw / 1_000,
                            (telemetry.power.system_mw % 1_000) / 100,
                            telemetry.power.battery_tenths_hours / 10,
                            telemetry.power.battery_tenths_hours % 10
                        ),
                        Rgb::EMERALD,
                    );
                } else {
                    term.push_line("Usage: prexure [eco | bal | perf]", Rgb::AMBER);
                }
            } else {
                term.push_line(
                    &alloc::format!(
                        "PreXure [{}]: active={} PL1={}mW PL2={}mW UV={}mV Sys={}.{}W SMC={}",
                        telemetry.power.prexure.profile,
                        telemetry.power.prexure.active,
                        telemetry.power.prexure.active_pl1_mw,
                        telemetry.power.prexure.active_pl2_mw,
                        telemetry.power.prexure.core_uv_mv,
                        telemetry.power.system_mw / 1_000,
                        (telemetry.power.system_mw % 1_000) / 100,
                        if telemetry.power.smc.present {
                            "ONLINE"
                        } else {
                            "ABSENT"
                        }
                    ),
                    Rgb::SKY_BLUE,
                );
            }
        }
        "exe" => {
            term.push_line(
                "Launching PE32+ (skyhawk_probe.exe) in isolated Ring-3 CR3...",
                Rgb::TEXT_MUTED,
            );
            let report = win32_abi::init();
            telemetry.win32 = report;
            if report.ready {
                term.push_line(
                    &alloc::format!(
                        "[PASS] CPL=3 CR3=0x{:012X} reloc={} IAT={} WriteFile={}B (leaked={} frames)",
                        report.cr3_phys,
                        report.relocs_applied,
                        report.imports_resolved,
                        report.bytes_written,
                        report.leaked_frames
                    ),
                    Rgb::EMERALD,
                );
            } else {
                term.push_line(
                    "[FAIL] Ring-3 PE32+ test failed (check serial log)",
                    Rgb::ROSE,
                );
            }
        }
        "uptime" => {
            let secs = arch::x86_64::pic::uptime_secs();
            let ticks = arch::x86_64::pic::ticks();
            term.push_line(
                &alloc::format!(
                    "Uptime: {:02}:{:02}:{:02} ({}s / {} PIT ticks @ 100 Hz)",
                    secs / 3_600,
                    (secs % 3_600) / 60,
                    secs % 60,
                    secs,
                    ticks
                ),
                Rgb::SKY_BLUE,
            );
        }
        "ver" | "about" => {
            term.push_line(
                "skyhawkOS B001 (Beta 1: NVMe, Win32 Disk I/O, Raven Files & Guarded Stacks) -- 90% Rust #![no_std] + 10% C++23",
                Rgb::SKY_BLUE,
            );
            term.push_line(
                "Lead Architect: Spencer | Co-dev: Gemini 4 Helium & Neon | Desktop: Raven",
                Rgb::TEXT_MAIN,
            );
        }
        "sec" => {
            let s = telemetry.sec;
            term.push_line(
                &alloc::format!(
                    "CPU Security: CR0.WP={} | SMEP={} | SMAP={} | UMIP={}",
                    if s.wp_enabled { "ON" } else { "OFF" },
                    if s.smep_enabled { "ON" } else { "N/A" },
                    if s.smap_enabled { "ON" } else { "N/A" },
                    if s.umip_enabled { "ON" } else { "N/A" }
                ),
                Rgb::EMERALD,
            );
            term.push_line(
                "Isolation: Ring-3 (CPL=3) + TSS.RSP0 + W^X + NX + SYSCALL/SYSRET active",
                Rgb::SKY_BLUE,
            );
            // Count scheduler-managed tasks; the boot task remains on its bootstrap stack.
            let guarded = arch::x86_64::sched::guarded_stack_count();
            term.push_line(
                &alloc::format!(
                    "Stack Guards : {} kernel task(s) [4KiB UNMAPPED] + Ring-3 PE guard [ON]",
                    guarded
                ),
                Rgb::EMERALD,
            );
            let fpu = arch::x86_64::fpu::status();
            term.push_line(
                &alloc::format!(
                    "FPU / SIMD : FXSR={} | SSE={} | SSE2={} | FCW=0x{:04X} | MXCSR=0x{:04X}",
                    if fpu.fxsr_supported { "ON" } else { "OFF" },
                    if fpu.sse_supported { "ON" } else { "OFF" },
                    if fpu.sse2_supported { "ON" } else { "OFF" },
                    fpu.fcw,
                    fpu.mxcsr
                ),
                if fpu.enabled {
                    Rgb::EMERALD
                } else {
                    Rgb::AMBER
                },
            );
        }
        "ring3" => {
            use arch::x86_64::syscall::Ring3Mode;
            let mode = match parts.next() {
                None => Ring3Mode::Normal,
                Some("attack") => Ring3Mode::AttackCli,
                Some("attack-mem") => Ring3Mode::AttackKernelRead,
                Some("attack-umip") => Ring3Mode::AttackUmip,
                Some(other) => {
                    term.push_line(
                        &alloc::format!(
                            "Unknown ring3 mode '{}'. Use: ring3 [attack|attack-mem|attack-umip]",
                            other
                        ),
                        Rgb::AMBER,
                    );
                    return false;
                }
            };

            match mode {
                Ring3Mode::Normal => term.push_line(
                    "Spawning private CR3 AddressSpace -> Ring 3 SYSCALL/SYSRET...",
                    Rgb::TEXT_MUTED,
                ),
                Ring3Mode::AttackCli => term.push_line(
                    "Spawning rogue CR3 task (executes privileged 'cli')...",
                    Rgb::AMBER,
                ),
                Ring3Mode::AttackKernelRead => term.push_line(
                    "Spawning rogue CR3 task (reads kernel heap 0xFFFF900000000000)...",
                    Rgb::AMBER,
                ),
                Ring3Mode::AttackUmip => term.push_line(
                    "Spawning rogue CR3 task (executes 'sgdt [rsp]' to test UMIP)...",
                    Rgb::AMBER,
                ),
            }

            match arch::x86_64::syscall::run_ring3_test(mode) {
                Ok(res) => {
                    let leak_col = if res.leaked_frames == 0 {
                        Rgb::EMERALD
                    } else {
                        Rgb::ROSE
                    };
                    if let Some(vec) = res.fault_vector {
                        let name = if vec == 14 { "#PF" } else { "#GP" };
                        term.push_line(
                            &alloc::format!(
                                "[BLOCKED] CR3=0x{:012X} trapped vector {} ({}) -> task killed, OS safe!",
                                res.cr3_phys,
                                vec,
                                name
                            ),
                            Rgb::EMERALD,
                        );
                        term.push_line(
                            &alloc::format!(
                                "[PMM ] AddressSpace dropped (leaked={} frames)",
                                res.leaked_frames
                            ),
                            leak_col,
                        );
                    } else {
                        term.push_line(&alloc::format!("[RING3] {}", res.output), Rgb::SKY_BLUE);
                        term.push_line(
                            &alloc::format!(
                                "[PASS] CR3=0x{:012X} SYS_EXIT={} (leaked={} frames)",
                                res.cr3_phys,
                                res.exit_code,
                                res.leaked_frames
                            ),
                            leak_col,
                        );
                    }
                }
                Err(e) => term.push_line(&alloc::format!("[FAIL] {}", e), Rgb::ROSE),
            }
        }
        "ps" => {
            let (tasks, total_sw) = arch::x86_64::sched::snapshot();
            term.push_line(
                "PID  STATE     SWITCHES  GUARD           NAME",
                Rgb::SKY_BLUE,
            );
            for t in &tasks {
                let col = match t.state {
                    arch::x86_64::sched::TaskState::Running => Rgb::EMERALD,
                    arch::x86_64::sched::TaskState::Ready => Rgb::SKY_BLUE,
                    arch::x86_64::sched::TaskState::Sleeping => Rgb::TEXT_MAIN,
                    arch::x86_64::sched::TaskState::Blocked => Rgb::TEXT_MUTED,
                };
                // PID 0 uses the boot stack; spawned tasks show their guard-page VA.
                let guard_str = if t.guard_va != 0 {
                    alloc::format!("0x{:012X}", t.guard_va & 0xFFFF_FFFF_FFFF)
                } else {
                    alloc::string::String::from("BOOT-STACK    ")
                };
                term.push_line(
                    &alloc::format!(
                        "{:>3}  {:<8}  {:>8}  {}  {}",
                        t.id,
                        t.state.as_str(),
                        t.switches,
                        guard_str,
                        t.name
                    ),
                    col,
                );
            }
            let prex_ticks = PREXURE_DAEMON_TICKS.load(core::sync::atomic::Ordering::Relaxed);
            let idle_ticks = IDLE_WORKER_TICKS.load(core::sync::atomic::Ordering::Relaxed);
            term.push_line(
                &alloc::format!(
                    "Total switches: {} | prexure-d: {} ticks | idle-worker: {} ticks",
                    total_sw,
                    prex_ticks,
                    idle_ticks
                ),
                Rgb::TEXT_MUTED,
            );
            let ap = arch::x86_64::apic::status();
            let lapic_state = if ap.enabled {
                "ACTIVE"
            } else if ap.present {
                "STANDBY"
            } else {
                "N/A"
            };
            term.push_line(
                &alloc::format!(
                    "LAPIC: {} (ID={} ver=0x{:02X} 0x{:08X} {}/10ms) | ticks={} spur={} | Preempts: {}",
                    lapic_state,
                    ap.apic_id,
                    ap.version,
                    ap.phys_base,
                    ap.ticks_per_10ms,
                    arch::x86_64::apic::ticks(),
                    arch::x86_64::apic::spurious_count(),
                    arch::x86_64::sched::preemptions()
                ),
                if ap.enabled { Rgb::EMERALD } else { Rgb::AMBER },
            );
        }
        "preempt" => {
            if !arch::x86_64::apic::is_enabled() {
                term.push_line(
                    "[WARN] Local APIC timer offline; preemption test skipped.",
                    Rgb::AMBER,
                );
                return false;
            }
            let pid = PREEMPT_WORKER_PID.load(core::sync::atomic::Ordering::Acquire);
            if pid == u32::MAX {
                term.push_line("[FAIL] preempt-worker task not spawned.", Rgb::ROSE);
                return false;
            }

            term.push_line(
                "Waking non-yielding CPU-hog task (300 ms spin, 0 yields)...",
                Rgb::AMBER,
            );

            let pre_before = arch::x86_64::sched::preemptions();
            let apic_before = arch::x86_64::apic::ticks();
            let stop_tick = apic_before.saturating_add(30);

            BURN_ITERS.store(0, core::sync::atomic::Ordering::Release);
            BURN_STOP_TICK.store(stop_tick, core::sync::atomic::Ordering::Release);
            BURN_DONE.store(false, core::sync::atomic::Ordering::Release);
            arch::x86_64::sched::wake(pid);

            let mut shell_turns: u64 = 0;
            while !BURN_DONE.load(core::sync::atomic::Ordering::Acquire) {
                shell_turns += 1;
                x86_64::instructions::hlt();
            }

            let pre_delta = arch::x86_64::sched::preemptions().saturating_sub(pre_before);
            let apic_delta = arch::x86_64::apic::ticks().saturating_sub(apic_before);
            let iters = BURN_ITERS.load(core::sync::atomic::Ordering::Acquire);
            term.push_line(
                &alloc::format!(
                    "[PASS] LAPIC preempted CPU-hog +{} times over {}ms ({} spin iters, shell_turns={})",
                    pre_delta,
                    apic_delta * 10,
                    iters,
                    shell_turns
                ),
                if pre_delta > 0 { Rgb::EMERALD } else { Rgb::AMBER },
            );
        }
        "mouse" => {
            let m = drivers::mouse::snapshot();
            term.push_line(
                &alloc::format!(
                    "PS/2 Mouse (IRQ12): {} | Pos=({}, {}) | Buttons=[L:{} M:{} R:{}]",
                    if m.present { "ONLINE" } else { "OFFLINE" },
                    m.x,
                    m.y,
                    if m.left { 1 } else { 0 },
                    if m.middle { 1 } else { 0 },
                    if m.right { 1 } else { 0 }
                ),
                if m.present { Rgb::EMERALD } else { Rgb::AMBER },
            );
            term.push_line(
                &alloc::format!(
                    "Telemetry: {} PS/2 IRQ12 + {} USB xHCI packets | {} left-clicks",
                    m.packets,
                    m.usb_packets,
                    m.clicks
                ),
                Rgb::SKY_BLUE,
            );
        }
        "usb" => {
            let Some(xs) = drivers::xhci::status() else {
                term.push_line("No USB xHCI controller online.", Rgb::AMBER);
                return false;
            };
            term.push_line(
                &alloc::format!(
                    "USB xHCI v{:x}.{:02x} (BAR0=0x{:012X}, ctx={}B, {} slots, {} ports):",
                    xs.version >> 8,
                    xs.version & 0xFF,
                    xs.bar0_phys,
                    xs.ctx_size,
                    xs.max_slots,
                    xs.max_ports
                ),
                Rgb::EMERALD,
            );
            if xs.devices.is_empty() {
                term.push_line(
                    "  No USB HID boot keyboard/mouse attached.",
                    Rgb::TEXT_MUTED,
                );
            } else {
                for d in &xs.devices {
                    term.push_line(
                        &alloc::format!(
                            "  Port {:>2} Slot {:>2} | {:<12} | {:04X}:{:04X} | spd={} DCI={} MPS={}B | reports={}",
                            d.port,
                            d.slot_id,
                            d.kind.as_str(),
                            d.vendor_id,
                            d.product_id,
                            d.speed,
                            d.ep_dci,
                            d.max_packet,
                            d.reports
                        ),
                        Rgb::SKY_BLUE,
                    );
                }
            }
        }
        "lspci" => {
            let devs = drivers::pci::list();
            if devs.is_empty() {
                term.push_line("No PCI/PCIe devices enumerated.", Rgb::AMBER);
            } else {
                term.push_line(
                    "BDF      VID:DID    VENDOR       CLASS           IRQ  MMIO BAR",
                    Rgb::SKY_BLUE,
                );
                for d in &devs {
                    let bar0_64 = drivers::pci::read_bar_mmio_64(d, 0);
                    let bar_str = if d.is_ahci() {
                        alloc::format!("ABAR=0x{:08X}", d.abar_phys())
                    } else if bar0_64 != 0 {
                        alloc::format!("BAR0=0x{:010X}", bar0_64)
                    } else if d.header_type == 1 {
                        String::from("PCIe Bridge")
                    } else {
                        String::from("-")
                    };
                    let col = if d.is_ahci() || d.is_nvme() {
                        Rgb::EMERALD
                    } else {
                        Rgb::TEXT_MAIN
                    };
                    term.push_line(
                        &alloc::format!(
                            "{:02X}:{:02X}.{}  {:04X}:{:04X}  {:<11}  {:<14}  {:>3}  {}",
                            d.bus,
                            d.device,
                            d.function,
                            d.vendor_id,
                            d.device_id,
                            drivers::pci::vendor_name(d.vendor_id),
                            drivers::pci::class_name(d.class_code, d.subclass, d.prog_if),
                            d.irq_line,
                            bar_str
                        ),
                        col,
                    );
                }
                term.push_line(
                    &alloc::format!("Total: {} PCI/PCIe device(s) discovered", devs.len()),
                    Rgb::TEXT_MUTED,
                );
            }
        }
        "acpi" => {
            let Some(ac) = arch::x86_64::acpi::summary() else {
                term.push_line(
                    "ACPI not initialized (no RSDP from bootloader).",
                    Rgb::AMBER,
                );
                return false;
            };
            if !ac.present {
                term.push_line("ACPI RSDP invalid or absent.", Rgb::AMBER);
                return false;
            }
            term.push_line(
                &alloc::format!(
                    "ACPI RSDP rev={} OEM='{}' (RSDP @ 0x{:012X}, {}, {} tables):",
                    ac.revision,
                    ac.oem_id,
                    ac.rsdp_phys,
                    if ac.using_xsdt { "XSDT" } else { "RSDT" },
                    ac.tables.len()
                ),
                Rgb::SKY_BLUE,
            );
            for t in &ac.tables {
                term.push_line(
                    &alloc::format!(
                        "  [{}] rev={} len={:>5}B OEM={:<6} phys=0x{:012X} csum={}",
                        t.sig_str(),
                        t.revision,
                        t.length,
                        t.oem_id,
                        t.phys_addr,
                        if t.checksum_ok { "OK" } else { "BAD" }
                    ),
                    if t.checksum_ok {
                        Rgb::TEXT_MAIN
                    } else {
                        Rgb::ROSE
                    },
                );
            }
            if ac.madt.present {
                term.push_line(
                    &alloc::format!(
                        "MADT: {} CPU(s) | LAPIC=0x{:08X} | IOAPIC={} (0x{:08X}) | ISOs={} | 8259={}",
                        ac.madt.cpu_count,
                        ac.madt.lapic_phys,
                        ac.madt.ioapic_count,
                        ac.madt.ioapic_phys,
                        ac.madt.iso_count,
                        if ac.madt.has_legacy_pic { "YES" } else { "NO" }
                    ),
                    Rgb::EMERALD,
                );
            }
            if ac.fadt.present {
                let i8042 = match ac.fadt.has_i8042() {
                    Some(true) => "PRESENT",
                    Some(false) => "ABSENT (USB/SPI needed)",
                    None => "ACPIv1",
                };
                term.push_line(
                    &alloc::format!(
                        "FADT: {} | SCI=IRQ{} | PM_TMR=0x{:04X} | PM1a=0x{:04X} | i8042={}",
                        ac.fadt.profile_name(),
                        ac.fadt.sci_irq,
                        ac.fadt.pm_tmr_blk,
                        ac.fadt.pm1a_cnt_blk,
                        i8042
                    ),
                    Rgb::EMERALD,
                );
            }
            for m in &ac.mcfg {
                term.push_line(
                    &alloc::format!(
                        "MCFG: PCIe ECAM=0x{:012X} seg={} buses {:02X}..{:02X}",
                        m.base_phys,
                        m.segment,
                        m.start_bus,
                        m.end_bus
                    ),
                    Rgb::SKY_BLUE,
                );
            }
        }
        "hwprobe" => {
            let vendor_end = telemetry
                .cpu
                .vendor
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(telemetry.cpu.vendor.len());
            let vendor = core::str::from_utf8(&telemetry.cpu.vendor[..vendor_end]).unwrap_or("?");
            let devs = drivers::pci::list();
            let has_xhci = devs
                .iter()
                .any(|d| d.class_code == 0x0C && d.subclass == 0x03 && d.prog_if == 0x30);
            let has_nvme = drivers::pci::find_nvme().is_some();
            let has_ahci = drivers::pci::find_ahci().is_some();
            let has_apple_pci = devs.iter().any(|d| d.vendor_id == 0x106B);
            let acpi_opt = arch::x86_64::acpi::summary();

            term.push_line(
                "=== SKYHAWKOS BARE-METAL / A1707 HARDWARE PROBE ===",
                Rgb::SKY_BLUE,
            );
            term.push_line(
                &alloc::format!(
                    "Platform : {} | CPU: {} Fam {} Mod {} Step {} | HWP={}",
                    if telemetry.cpu.is_hypervisor != 0 {
                        "HYPERVISOR (VM)"
                    } else {
                        "BARE METAL SILICON"
                    },
                    vendor,
                    telemetry.cpu.family,
                    telemetry.cpu.model,
                    telemetry.cpu.stepping,
                    if telemetry.cpu.has_hwp != 0 {
                        "YES"
                    } else {
                        "NO"
                    }
                ),
                if telemetry.cpu.is_hypervisor == 0 {
                    Rgb::EMERALD
                } else {
                    Rgb::TEXT_MAIN
                },
            );
            term.push_line(
                &alloc::format!(
                    "Power    : AppleSMC={} | PreXure RAPL={} (rc={}) | MSR 0x150 UV={}mV (rc={})",
                    if telemetry.power.smc.present {
                        "LIVE"
                    } else {
                        "ABSENT"
                    },
                    if telemetry.power.prexure.active {
                        "ACTIVE"
                    } else {
                        "STANDBY"
                    },
                    telemetry.power.prexure.rapl_rc,
                    telemetry.power.prexure.core_uv_mv,
                    telemetry.power.prexure.uv_rc
                ),
                if telemetry.power.prexure.active {
                    Rgb::EMERALD
                } else {
                    Rgb::AMBER
                },
            );
            if let Some(ac) = acpi_opt.as_ref().filter(|a| a.present) {
                term.push_line(
                    &alloc::format!(
                        "ACPI     : OEM='{}' | CPUs={} | Profile={} | ECAM={} | i8042={:?}",
                        ac.oem_id,
                        ac.madt.cpu_count,
                        ac.fadt.profile_name(),
                        if ac.mcfg.is_empty() { "NONE" } else { "OK" },
                        ac.fadt.has_i8042()
                    ),
                    Rgb::EMERALD,
                );
            } else {
                term.push_line("ACPI     : UNAVAILABLE", Rgb::AMBER);
            }
            term.push_line(
                &alloc::format!(
                    "PCIe Bus : {} devs | AHCI={} | NVMe={} | USB-xHCI={} | Apple-PCI={}",
                    devs.len(),
                    if has_ahci { "YES" } else { "NO" },
                    if has_nvme { "YES" } else { "NO" },
                    if has_xhci { "YES" } else { "NO" },
                    if has_apple_pci { "YES" } else { "NO" }
                ),
                Rgb::SKY_BLUE,
            );
            let m = drivers::mouse::snapshot();
            let usb_hids = drivers::xhci::status()
                .map(|s| s.devices.len())
                .unwrap_or(0);
            term.push_line(
                &alloc::format!(
                    "Input/FS : PS/2 Mouse={} | USB HID={} | /disk FAT32={}",
                    if m.present { "ONLINE" } else { "OFFLINE" },
                    usb_hids,
                    if fs::fat32::info().is_some() {
                        "MOUNTED"
                    } else {
                        "NONE"
                    }
                ),
                Rgb::TEXT_MAIN,
            );
        }
        "smc" => {
            let smc = power::applesmc::probe_and_sample();
            if smc.present {
                term.push_line(
                    &alloc::format!(
                        "AppleSMC LIVE ({} keys): PSTR={}mW | PCPC={}mW | PCPG={}mW",
                        smc.key_count,
                        smc.pstr_mw,
                        smc.pcpc_mw,
                        smc.pcpg_mw
                    ),
                    Rgb::EMERALD,
                );
                term.push_line(
                    &alloc::format!(
                        "Battery: {}/{} mAh @ {}mV | Fan0: actual={} RPM target={} RPM",
                        smc.batt_rem_mah,
                        smc.batt_full_mah,
                        smc.batt_voltage_mv,
                        smc.fan0_actual_rpm,
                        smc.fan0_target_rpm
                    ),
                    Rgb::SKY_BLUE,
                );
            } else {
                term.push_line(
                    "AppleSMC (0x300/0x304): ABSENT (QEMU / non-Apple laptop)",
                    Rgb::AMBER,
                );
            }

            let mut rapl = ffi_cpp::RaplStatus::default();
            let rapl_rc = unsafe { ffi_cpp::skyhawk_rapl_read(&mut rapl) };
            if rapl_rc == ffi_cpp::SHIM_OK {
                term.push_line(
                    &alloc::format!(
                        "Intel RAPL: PL1={}mW (en={} cl={}) | PL2={}mW | TDP={}mW | locked={}",
                        rapl.pl1_mw,
                        rapl.pl1_enabled,
                        rapl.pl1_clamped,
                        rapl.pl2_mw,
                        rapl.tdp_mw,
                        rapl.locked
                    ),
                    Rgb::EMERALD,
                );
            } else {
                term.push_line(
                    &alloc::format!(
                        "Intel RAPL (MSR 0x610): guarded/unavailable (rc={})",
                        rapl_rc
                    ),
                    Rgb::TEXT_MUTED,
                );
            }

            let mut core_mv: i16 = 0;
            let mut cache_mv: i16 = 0;
            let mut igpu_mv: i16 = 0;
            let rc_core = unsafe {
                ffi_cpp::skyhawk_oc_read_voltage_mv(ffi_cpp::PLANE_CPU_CORE, &mut core_mv)
            };
            let _ = unsafe {
                ffi_cpp::skyhawk_oc_read_voltage_mv(ffi_cpp::PLANE_CPU_CACHE, &mut cache_mv)
            };
            let _ = unsafe {
                ffi_cpp::skyhawk_oc_read_voltage_mv(ffi_cpp::PLANE_INTEL_GPU, &mut igpu_mv)
            };
            if rc_core == ffi_cpp::SHIM_OK {
                term.push_line(
                    &alloc::format!(
                        "VoltageShift (MSR 0x150): Core={}mV | Cache={}mV | iGPU={}mV",
                        core_mv,
                        cache_mv,
                        igpu_mv
                    ),
                    Rgb::EMERALD,
                );
            } else {
                term.push_line(
                    &alloc::format!("VoltageShift (MSR 0x150): guarded/locked (rc={})", rc_core),
                    Rgb::TEXT_MUTED,
                );
            }
        }
        "hwlog" => {
            use core::fmt::Write as _;
            let mut report = alloc::string::String::new();
            let vendor_end = telemetry
                .cpu
                .vendor
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(telemetry.cpu.vendor.len());
            let vendor = core::str::from_utf8(&telemetry.cpu.vendor[..vendor_end]).unwrap_or("?");

            let _ = writeln!(report, "skyhawkOS B001 Bare-Metal Hardware Field Report");
            let _ = writeln!(report, "===============================================");
            let _ = writeln!(
                report,
                "Platform : {} | CPU: {} Fam={} Mod={} Step={} | HWP={} | Base={}MHz Max={}MHz",
                if telemetry.cpu.is_hypervisor != 0 {
                    "HYPERVISOR"
                } else {
                    "BARE-METAL"
                },
                vendor,
                telemetry.cpu.family,
                telemetry.cpu.model,
                telemetry.cpu.stepping,
                telemetry.cpu.has_hwp,
                telemetry.cpu.base_mhz,
                telemetry.cpu.max_mhz
            );
            let _ = writeln!(
                report,
                "Power    : Profile={} | Sys={}mW | AppleSMC={} (PSTR={}mW FAN={}RPM) | RAPL_rc={} | UV={}mV (rc={})",
                telemetry.power.prexure.profile,
                telemetry.power.system_mw,
                telemetry.power.smc.present,
                telemetry.power.smc.pstr_mw,
                telemetry.power.smc.fan0_actual_rpm,
                telemetry.power.prexure.rapl_rc,
                telemetry.power.prexure.core_uv_mv,
                telemetry.power.prexure.uv_rc
            );
            if let Some(ac) = arch::x86_64::acpi::summary().filter(|a| a.present) {
                let _ = writeln!(
                    report,
                    "ACPI     : rev={} OEM={} CPUs={} Profile={} i8042={:?} Tables={}",
                    ac.revision,
                    ac.oem_id,
                    ac.madt.cpu_count,
                    ac.fadt.profile_name(),
                    ac.fadt.has_i8042(),
                    ac.tables.len()
                );
            }
            let devs = drivers::pci::list();
            let _ = writeln!(report, "PCIe     : {} device(s)", devs.len());
            for d in &devs {
                let _ = writeln!(
                    report,
                    "  {:02X}:{:02X}.{} {:04X}:{:04X} {} {}",
                    d.bus,
                    d.device,
                    d.function,
                    d.vendor_id,
                    d.device_id,
                    drivers::pci::vendor_name(d.vendor_id),
                    drivers::pci::class_name(d.class_code, d.subclass, d.prog_if)
                );
            }
            if let Some(xs) = drivers::xhci::status() {
                let _ = writeln!(
                    report,
                    "USB xHCI : v{:x}.{:02x} BAR0=0x{:012X} ctx={}B HIDs={}",
                    xs.version >> 8,
                    xs.version & 0xFF,
                    xs.bar0_phys,
                    xs.ctx_size,
                    xs.devices.len()
                );
            }

            serial_println!("\n{}", report);
            match fs::fat32::write("HWLOG.TXT", report.as_bytes()) {
                Ok(n) => term.push_line(
                    &alloc::format!(
                        "[PASS] Saved {} bytes to /disk/HWLOG.TXT (and dumped to serial)",
                        n
                    ),
                    Rgb::EMERALD,
                ),
                Err(e) => term.push_line(
                    &alloc::format!(
                        "[OK] Hardware report dumped to COM1 serial; /disk write failed: {}",
                        e
                    ),
                    Rgb::SKY_BLUE,
                ),
            }
        }
        "disk" => {
            let Some(info) = drivers::ahci::info() else {
                term.push_line("No AHCI SATA disk attached.", Rgb::AMBER);
                return false;
            };
            if matches!(parts.next(), Some("format")) {
                term.push_line("Formatting SATA disk as FAT32 ('SKYHAWKOS')...", Rgb::AMBER);
                match fs::fat32::format() {
                    Ok(fi) => term.push_line(
                        &alloc::format!(
                            "[PASS] Formatted /disk '{}' ({}B clusters, {}/{} free clusters)",
                            fi.label,
                            fi.cluster_bytes,
                            fi.free_clusters,
                            fi.total_clusters
                        ),
                        Rgb::EMERALD,
                    ),
                    Err(e) => {
                        term.push_line(&alloc::format!("[FAIL] Format failed: {}", e), Rgb::ROSE)
                    }
                }
            } else {
                term.push_line(
                    &alloc::format!(
                        "AHCI v{}.{} (ABAR=0x{:08X}) | Port {}: '{}'",
                        info.version_major,
                        info.version_minor,
                        info.abar_phys,
                        info.port,
                        info.model
                    ),
                    Rgb::EMERALD,
                );
                term.push_line(
                    &alloc::format!(
                        "Capacity: {} MiB ({} sectors x 512B) | DMA I/O: reads={} writes={}",
                        info.size_mb,
                        info.sectors,
                        info.reads,
                        info.writes
                    ),
                    Rgb::SKY_BLUE,
                );
                if let Some(fi) = fs::fat32::info() {
                    let free_kb = fi.free_clusters as u64 * fi.cluster_bytes as u64 / 1024;
                    let total_kb = fi.total_clusters as u64 * fi.cluster_bytes as u64 / 1024;
                    term.push_line(
                        &alloc::format!(
                            "FAT32 /disk: '{}' (LBA={}, {}B clusters, {}/{} KiB free)",
                            fi.label,
                            fi.part_lba,
                            fi.cluster_bytes,
                            free_kb,
                            total_kb
                        ),
                        Rgb::EMERALD,
                    );
                } else {
                    term.push_line("FAT32 /disk: unmounted -- run 'disk format'", Rgb::AMBER);
                }
            }
        }
        "nvme" => {
            let Some(ni) = drivers::nvme::info() else {
                term.push_line("No NVMe Express SSD online.", Rgb::AMBER);
                return false;
            };

            if matches!(parts.next(), Some("test")) {
                const SCRATCH_LBA: u64 = 64;
                const MAGIC: &[u8; 8] = b"SKYNVME!";
                let mut prev = alloc::vec![0u8; ni.block_size];
                if drivers::nvme::read_blocks(SCRATCH_LBA, 1, &mut prev).is_ok() {
                    if &prev[0..8] == MAGIC {
                        let prev_seq = u64::from_le_bytes(prev[8..16].try_into().unwrap_or([0; 8]));
                        let prev_ticks =
                            u64::from_le_bytes(prev[16..24].try_into().unwrap_or([0; 8]));
                        term.push_line(
                            &alloc::format!(
                                "[PERSIST] Found prior NVMe stamp on LBA {}: seq=#{} (saved at {}ms)",
                                SCRATCH_LBA,
                                prev_seq,
                                prev_ticks * 10
                            ),
                            Rgb::SKY_BLUE,
                        );
                    } else {
                        term.push_line(
                            &alloc::format!(
                                "[NVME] LBA {} currently blank -- writing first persistent stamp...",
                                SCRATCH_LBA
                            ),
                            Rgb::TEXT_MUTED,
                        );
                    }
                }

                let next_seq = if &prev[0..8] == MAGIC {
                    u64::from_le_bytes(prev[8..16].try_into().unwrap_or([0; 8])).saturating_add(1)
                } else {
                    1
                };
                let now_ticks = arch::x86_64::pic::ticks();

                let mut tx = alloc::vec![0u8; ni.block_size];
                tx[0..8].copy_from_slice(MAGIC);
                tx[8..16].copy_from_slice(&next_seq.to_le_bytes());
                tx[16..24].copy_from_slice(&now_ticks.to_le_bytes());
                let tag = b"skyhawkOS B001 NVMe PCIe PRP1 DMA Persistent Block OK";
                tx[24..24 + tag.len()].copy_from_slice(tag);

                match drivers::nvme::write_blocks(SCRATCH_LBA, 1, &tx) {
                    Ok(()) => {
                        let mut rx = alloc::vec![0u8; ni.block_size];
                        match drivers::nvme::read_blocks(SCRATCH_LBA, 1, &mut rx) {
                            Ok(()) if rx == tx => {
                                serial_println!(
                                    "[NVME] Persistence PASS on LBA {} (seq=#{}, {}/{}B match)",
                                    SCRATCH_LBA,
                                    next_seq,
                                    ni.block_size,
                                    ni.block_size
                                );
                                term.push_line(
                                    &alloc::format!(
                                        "[PASS] NVMe DMA write + read-back verified on LBA {} (seq=#{}, {}/{}B match)",
                                        SCRATCH_LBA,
                                        next_seq,
                                        ni.block_size,
                                        ni.block_size
                                    ),
                                    Rgb::EMERALD,
                                );
                            }
                            Ok(()) => term.push_line("[FAIL] NVMe read-back mismatch!", Rgb::ROSE),
                            Err(e) => term
                                .push_line(&alloc::format!("[FAIL] NVMe read: {}", e), Rgb::ROSE),
                        }
                    }
                    Err(e) => {
                        term.push_line(&alloc::format!("[FAIL] NVMe write: {}", e), Rgb::ROSE)
                    }
                }
            } else {
                term.push_line(
                    &alloc::format!(
                        "NVMe v{}.{}.{} (BAR0=0x{:012X}) | NS{}: '{}' SN={} FW={}",
                        ni.version_major,
                        ni.version_minor,
                        ni.version_tertiary,
                        ni.bar0_phys,
                        ni.nsid,
                        ni.model,
                        ni.serial,
                        ni.firmware
                    ),
                    Rgb::EMERALD,
                );
                term.push_line(
                    &alloc::format!(
                        "Capacity: {} MiB ({} blocks x {}B) | DMA I/O: reads={} writes={}",
                        ni.size_mb,
                        ni.blocks,
                        ni.block_size,
                        ni.reads,
                        ni.writes
                    ),
                    Rgb::SKY_BLUE,
                );
                term.push_line(
                    "Tip: run 'nvme test' to verify NVMe PRP1 DMA persistence across reboots",
                    Rgb::TEXT_MUTED,
                );
            }
        }
        "clear" | "cls" => {
            term.clear();
        }
        _ => {
            term.push_line(
                &alloc::format!(
                    "Unknown command '{}'. Type 'help' for available commands.",
                    head
                ),
                Rgb::AMBER,
            );
        }
    }

    topbar_dirty
}

fn build_diag_info(
    t: &BootTelemetry,
    screen_w: usize,
    screen_h: usize,
    bpp: u16,
) -> desktop_raven::compositor::DiagnosticsInfo<'_> {
    let vendor_end = t
        .cpu
        .vendor
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(t.cpu.vendor.len());
    let cpu_vendor = core::str::from_utf8(&t.cpu.vendor[..vendor_end]).unwrap_or("Unknown");
    desktop_raven::compositor::DiagnosticsInfo {
        screen_w,
        screen_h,
        bpp,
        usable_ram_mb: t.usable_ram_mb,
        hhdm_offset: t.hhdm_offset,
        cpu_vendor,
        cpu_family: t.cpu.family,
        cpu_model: t.cpu.model,
        cpu_stepping: t.cpu.stepping,
        is_hypervisor: t.cpu.is_hypervisor != 0,
        prexure_active: t.power.prexure.active,
        prexure_profile: t.power.prexure.profile,
        prexure_pl1_mw: t.power.prexure.active_pl1_mw,
        prexure_pl2_mw: t.power.prexure.active_pl2_mw,
        prexure_rapl_rc: t.power.prexure.rapl_rc,
        prexure_uv_mv: t.power.prexure.core_uv_mv,
        prexure_uv_rc: t.power.prexure.uv_rc,
        idt_ok: t.idt_verified,
        heap_size_kb: t.mem.heap_size_kb,
        heap_ok: t.mem.heap_verified,
        free_frames: t.mem.free_frames,
        smc_present: t.power.smc.present,
        smc_pstr_mw: t.power.smc.pstr_mw,
        smc_fan_rpm: t.power.smc.fan0_actual_rpm,
        win32_ready: t.win32.ready,
        win32_relocs: t.win32.relocs_applied,
        win32_imports: t.win32.imports_resolved,
    }
}

fn build_files_panel_info() -> desktop_raven::compositor::FilesPanelInfo {
    let initrd_files = fs::list()
        .into_iter()
        .map(|(name, size)| {
            let is_exe = name.ends_with(".exe") || name.ends_with(".EXE");
            desktop_raven::compositor::FileEntryInfo { name, size, is_exe }
        })
        .collect();

    let (disk_mounted, disk_label, disk_free_kb, disk_total_kb, disk_files) =
        if let Some(fi) = fs::fat32::info() {
            let free_kb = (fi.free_clusters as u64 * fi.cluster_bytes as u64) / 1024;
            let total_kb = (fi.total_clusters as u64 * fi.cluster_bytes as u64) / 1024;
            let files = fs::fat32::list()
                .into_iter()
                .map(|(name, size)| {
                    let is_exe = name.ends_with(".exe") || name.ends_with(".EXE");
                    desktop_raven::compositor::FileEntryInfo { name, size, is_exe }
                })
                .collect();
            (true, fi.label, free_kb, total_kb, files)
        } else {
            (
                false,
                alloc::string::String::new(),
                0,
                0,
                alloc::vec::Vec::new(),
            )
        };

    desktop_raven::compositor::FilesPanelInfo {
        disk_mounted,
        disk_label,
        disk_free_kb,
        disk_total_kb,
        initrd_files,
        disk_files,
    }
}

fn build_prexure_panel_info(t: &BootTelemetry) -> desktop_raven::compositor::PrexurePanelInfo<'_> {
    desktop_raven::compositor::PrexurePanelInfo {
        profile: t.power.prexure.profile,
        active: t.power.prexure.active,
        system_mw: t.power.system_mw,
        battery_tenths_hours: t.power.battery_tenths_hours,
        pl1_mw: t.power.prexure.active_pl1_mw,
        pl2_mw: t.power.prexure.active_pl2_mw,
        core_uv_mv: t.power.prexure.core_uv_mv,
        hwp_active: t.power.prexure.hwp_active,
        hwp_epp: t.power.prexure.hwp_epp,
        smc_present: t.power.smc.present,
        daemon_ticks: PREXURE_DAEMON_TICKS.load(core::sync::atomic::Ordering::Relaxed),
        apic_ticks: arch::x86_64::apic::ticks(),
        preemptions: arch::x86_64::sched::preemptions(),
    }
}

#[no_mangle]
pub extern "C" fn kmain() -> ! {
    serial::init();

    serial_println!("============================================================");
    serial_println!("  skyhawkOS B001 (Beta 1: NVMe, Win32 Disk I/O & Raven Files)");
    serial_println!("  Lead Architect     : Spencer");
    serial_println!("  Co-Developed (AI)  : Gemini 4 Helium & Gemini 4 Neon");
    serial_println!("  Runtime Split      : 90% Rust (#![no_std]) + 10% C++23 Shim");
    serial_println!("============================================================");

    if !BASE_REVISION.is_supported() {
        serial_println!("[FATAL] Limine base revision unsupported by bootloader.");
        halt_forever();
    }

    let (idt_verified, sec_status) = arch::x86_64::init();

    let mem_report = match (
        HHDM_REQUEST.get_response(),
        MEMORY_MAP_REQUEST.get_response(),
    ) {
        (Some(hhdm), Some(mmap)) => arch::x86_64::memory::init(hhdm.offset(), mmap),
        _ => arch::x86_64::memory::MemoryReport::default(),
    };

    let hhdm_off = HHDM_REQUEST.get_response().map(|r| r.offset()).unwrap_or(0);
    if let Some(rsdp_resp) = RSDP_REQUEST.get_response() {
        let _ = arch::x86_64::acpi::init(rsdp_resp.address() as usize as u64, hhdm_off);
    } else {
        serial_println!("[ACPI] Limine RSDP request returned no response.");
    }

    if let Some(mod_resp) = MODULE_REQUEST.get_response() {
        let _ = fs::init(mod_resp.modules());
    } else {
        serial_println!("[FS  ] No Limine initrd module attached.");
    }

    arch::x86_64::pic::init();
    let _apic_status = arch::x86_64::apic::init();
    let _pci_count = drivers::pci::init();
    let _xhci_status = drivers::xhci::init();
    let _ahci_drive = drivers::ahci::init();
    let _nvme_drive = drivers::nvme::init();
    let _fat32_vol = fs::fat32::init();
    let win32_report = if mem_report.heap_verified {
        win32_abi::init()
    } else {
        win32_abi::Win32AbiReport::default()
    };

    let mut telemetry = collect_telemetry(idt_verified, sec_status, mem_report, win32_report);

    serial_println!("[BOOT] HHDM Offset   : 0x{:016X}", telemetry.hhdm_offset);
    serial_println!("[BOOT] Usable RAM    : {} MB", telemetry.usable_ram_mb);
    serial_println!(
        "[FFI ] CPU Vendor    : {} (Family {}, Model {}, Stepping {})",
        telemetry.cpu.vendor_str(),
        telemetry.cpu.family,
        telemetry.cpu.model,
        telemetry.cpu.stepping
    );
    serial_println!(
        "[FFI ] Capabilities  : intel={} msr={} hwp={} hypervisor={} base={}MHz max={}MHz",
        telemetry.cpu.is_intel,
        telemetry.cpu.has_msr,
        telemetry.cpu.has_hwp,
        telemetry.cpu.is_hypervisor,
        telemetry.cpu.base_mhz,
        telemetry.cpu.max_mhz
    );

    if let Some(fb_resp) = FRAMEBUFFER_REQUEST.get_response() {
        if let Some(fb) = fb_resp.framebuffers().next() {
            serial_println!(
                "[GOP ] Framebuffer   : {}x{} @ {} bpp (pitch={})",
                fb.width(),
                fb.height(),
                fb.bpp(),
                fb.pitch()
            );
            let mut canvas = RavenCanvas::from_limine(&fb);
            render_raven_boot_ui(&mut canvas, &telemetry);
            serial_println!("[UI  ] Raven GOP boot screen rendered successfully.");
        } else {
            serial_println!("[WARN] Limine returned zero GOP framebuffers.");
        }
    } else {
        serial_println!("[WARN] Limine framebuffer response unavailable.");
    }

    match arch::x86_64::syscall::run_ring3_test(arch::x86_64::syscall::Ring3Mode::Normal) {
        Ok(res) if res.fault_vector.is_none() && res.exit_code == 58 && res.leaked_frames == 0 => {
            serial_println!(
                "[RING3] Boot self-test PASS: CR3=0x{:012X} CPL=3 SYSCALL/SYSRET returned {} bytes (leaked={} frames)",
                res.cr3_phys,
                res.exit_code,
                res.leaked_frames
            );
        }
        Ok(res) => {
            serial_println!(
                "[RING3] Boot self-test unexpected CR3=0x{:012X} exit=0x{:X} fault={:?} leaked={}",
                res.cr3_phys,
                res.exit_code,
                res.fault_vector,
                res.leaked_frames
            );
        }
        Err(e) => serial_println!("[RING3] Boot self-test FAILED: {}", e),
    }
    let _kbd_present = drivers::keyboard::init();

    let mut raven_canvas = FRAMEBUFFER_REQUEST
        .get_response()
        .and_then(|resp| resp.framebuffers().next())
        .map(|fb| {
            desktop_raven::Canvas::new(desktop_raven::FramebufferInfo {
                addr: fb.addr(),
                width: fb.width() as usize,
                height: fb.height() as usize,
                pitch: fb.pitch() as usize,
                bpp: fb.bpp(),
                red_shift: fb.red_mask_shift(),
                green_shift: fb.green_mask_shift(),
                blue_shift: fb.blue_mask_shift(),
            })
        });

    let (scr_w, scr_h, fb_bpp) = FRAMEBUFFER_REQUEST
        .get_response()
        .and_then(|resp| resp.framebuffers().next())
        .map(|fb| (fb.width() as usize, fb.height() as usize, fb.bpp()))
        .unwrap_or((1280, 800, 32));

    let mut term = raven_canvas
        .as_ref()
        .map(|c| desktop_raven::terminal::RavenTerminal::new(c.width(), c.height()));
    let mut compositor = term
        .as_mut()
        .map(|t| desktop_raven::compositor::Compositor::new(scr_w, scr_h, t));
    let mouse_present = drivers::mouse::init(scr_w, scr_h);
    let usb_has_mouse = drivers::xhci::status()
        .map(|s| {
            s.devices
                .iter()
                .any(|d| d.kind == drivers::xhci::HidKind::Mouse)
        })
        .unwrap_or(false);

    if let Some(canvas) = raven_canvas.as_mut() {
        canvas.init_raven_wallpaper();
        if mouse_present || usb_has_mouse {
            let m = drivers::mouse::snapshot();
            canvas.set_cursor(m.x, m.y);
        }
        if let (Some(comp), Some(t)) = (compositor.as_ref(), term.as_ref()) {
            let diag = build_diag_info(&telemetry, scr_w, scr_h, fb_bpp);
            let prex = build_prexure_panel_info(&telemetry);
            let files = build_files_panel_info();
            comp.compose(canvas, &diag, &prex, &files, t, 0);
        }
    }

    serial_println!("[UI  ] desktop-raven floating window compositor online (4 windows).");
    serial_println!(
        "[OK  ] skyhawkOS B001 online — drag windows, click PreXure buttons, or type 'help'"
    );

    arch::x86_64::sched::init();
    let smc_arg = if telemetry.power.smc.present {
        1u64
    } else {
        0u64
    };
    let pid_prex = arch::x86_64::sched::spawn("prexure-d", prexure_daemon_task, smc_arg);
    let pid_idle = arch::x86_64::sched::spawn("idle-worker", idle_worker_task, 0);
    let pid_preempt = arch::x86_64::sched::spawn("preempt-worker", preempt_worker_task, 0);
    if let Some(pid) = pid_preempt {
        PREEMPT_WORKER_PID.store(pid, core::sync::atomic::Ordering::Release);
    }

    x86_64::instructions::interrupts::enable();

    arch::x86_64::sched::yield_now();
    let (tasks_now, boot_switches) = arch::x86_64::sched::snapshot();
    let prex_ok = PREXURE_DAEMON_TICKS.load(core::sync::atomic::Ordering::Relaxed);
    let idle_ok = IDLE_WORKER_TICKS.load(core::sync::atomic::Ordering::Relaxed);
    serial_println!(
        "[SCHED] Multitasking online: {} tasks (prexure-d={:?}, idle-worker={:?}) | self-test switches={} prex={} idle={}",
        tasks_now.len(),
        pid_prex,
        pid_idle,
        boot_switches,
        prex_ok,
        idle_ok
    );

    let mut last_sec: u64 = 0;
    let mut last_launch_tick: u64 = 0;

    loop {
        let mut full_compose = false;
        let mut body_dirty = false;
        let mut prompt_dirty = false;
        let mut topbar_dirty = false;

        while let Some(ev) = drivers::keyboard::poll_event() {
            if let Some(comp) = compositor.as_mut() {
                if !comp.is_terminal_on_top() {
                    comp.focus_terminal();
                    full_compose = true;
                }
            }
            if let Some(t) = term.as_mut() {
                match ev {
                    drivers::keyboard::KeyEvent::Char(ch) => {
                        t.push_char(ch);
                        prompt_dirty = true;
                    }
                    drivers::keyboard::KeyEvent::Backspace => {
                        t.backspace();
                        prompt_dirty = true;
                    }
                    drivers::keyboard::KeyEvent::Tab => {
                        t.tab_complete();
                        prompt_dirty = true;
                    }
                    drivers::keyboard::KeyEvent::Escape => {
                        t.clear_input();
                        prompt_dirty = true;
                    }
                    drivers::keyboard::KeyEvent::Enter => {
                        let cmd = t.commit_line();
                        if !cmd.is_empty() {
                            serial_println!("[SH  ] > {}", cmd);
                            if let (Some(canvas), Some(comp)) =
                                (raven_canvas.as_mut(), compositor.as_ref())
                            {
                                if full_compose {
                                    let now_s = arch::x86_64::pic::uptime_secs();
                                    let diag = build_diag_info(&telemetry, scr_w, scr_h, fb_bpp);
                                    let prex = build_prexure_panel_info(&telemetry);
                                    let files = build_files_panel_info();
                                    comp.compose(canvas, &diag, &prex, &files, t, now_s);
                                    full_compose = false;
                                }
                            }
                            if execute_raven_command(&cmd, t, raven_canvas.as_mut(), &mut telemetry)
                            {
                                full_compose = true;
                            }
                        }
                        body_dirty = true;
                    }
                }
            }
        }

        drivers::xhci::poll();
        if let Some(m) = drivers::mouse::poll_update() {
            if let Some(canvas) = raven_canvas.as_mut() {
                canvas.set_cursor(m.x, m.y);
            }
            if let (Some(comp), Some(t)) = (compositor.as_mut(), term.as_mut()) {
                match comp.handle_mouse(m.x, m.y, m.left, t) {
                    desktop_raven::compositor::CompositorAction::None => {}
                    desktop_raven::compositor::CompositorAction::Redraw => {
                        full_compose = true;
                    }
                    desktop_raven::compositor::CompositorAction::SetPrexureProfile(idx) => {
                        let prof = match idx {
                            0 => power::prexure::PrexureProfile::Eco85W,
                            1 => power::prexure::PrexureProfile::Balanced,
                            _ => power::prexure::PrexureProfile::Performance,
                        };
                        telemetry.power = power::apply_profile(&telemetry.cpu, prof);
                        serial_println!(
                            "[UI  ] PreXure Monitor switched profile -> {}",
                            telemetry.power.prexure.profile
                        );
                        full_compose = true;
                    }
                    desktop_raven::compositor::CompositorAction::LaunchFile(tab, row_idx) => {
                        let now_tick = arch::x86_64::pic::ticks();
                        if now_tick.saturating_sub(last_launch_tick) < 35 {
                            continue;
                        }
                        last_launch_tick = now_tick;
                        let files_now = build_files_panel_info();
                        let picked = if tab == 0 {
                            files_now
                                .initrd_files
                                .get(row_idx)
                                .map(|e| ("/initrd", e.clone()))
                        } else {
                            files_now
                                .disk_files
                                .get(row_idx)
                                .map(|e| ("/disk", e.clone()))
                        };
                        if let Some((mount, entry)) = picked {
                            let cmd = if entry.is_exe {
                                alloc::format!("run {}/{}", mount, entry.name)
                            } else {
                                alloc::format!("cat {}/{}", mount, entry.name)
                            };
                            comp.focus_terminal();
                            if let Some(canvas) = raven_canvas.as_mut() {
                                let now_s = arch::x86_64::pic::uptime_secs();
                                let diag = build_diag_info(&telemetry, scr_w, scr_h, fb_bpp);
                                let prex = build_prexure_panel_info(&telemetry);
                                comp.compose(canvas, &diag, &prex, &files_now, t, now_s);
                            }
                            t.push_line(
                                &alloc::format!("skyhawk> {}", cmd),
                                desktop_raven::theme_raven::Rgb::SKY_BLUE,
                            );
                            serial_println!("[UI  ] Raven Files clicked -> {}", cmd);
                            let _ = execute_raven_command(
                                &cmd,
                                t,
                                raven_canvas.as_mut(),
                                &mut telemetry,
                            );
                            full_compose = true;
                        }
                    }
                }
            }
        }

        let ticks = arch::x86_64::pic::ticks();
        let now_sec = ticks / arch::x86_64::pic::PIT_HZ;
        if now_sec != last_sec {
            last_sec = now_sec;
            topbar_dirty = true;
            if let Some(comp) = compositor.as_ref() {
                if comp.is_visible(desktop_raven::compositor::WindowId::Prexure) {
                    full_compose = true;
                }
            }
        }

        let blink_on = ((ticks / 50) & 1) == 0;
        if let Some(t) = term.as_mut() {
            if t.set_cursor(blink_on) {
                prompt_dirty = true;
            }
        }

        if let Some(canvas) = raven_canvas.as_mut() {
            if full_compose {
                if let (Some(comp), Some(t)) = (compositor.as_ref(), term.as_ref()) {
                    let diag = build_diag_info(&telemetry, scr_w, scr_h, fb_bpp);
                    let prex = build_prexure_panel_info(&telemetry);
                    let files = build_files_panel_info();
                    comp.compose(canvas, &diag, &prex, &files, t, now_sec);
                }
            } else {
                if topbar_dirty {
                    if let Some(comp) = compositor.as_ref() {
                        let tb = comp.topbar_state(
                            telemetry.power.prexure.profile,
                            telemetry.power.system_mw,
                            telemetry.power.battery_tenths_hours,
                            now_sec,
                        );
                        desktop_raven::topbar::render(canvas, &tb);
                    }
                }
                if let (Some(comp), Some(t)) = (compositor.as_ref(), term.as_ref()) {
                    if comp.is_terminal_on_top() {
                        if body_dirty {
                            t.render_body(canvas);
                        } else if prompt_dirty {
                            t.render_prompt_line(canvas);
                        }
                    }
                }
                canvas.present();
            }
        }

        arch::x86_64::sched::yield_now();
        x86_64::instructions::hlt();
    }
}

fn halt_forever() -> ! {
    x86_64::instructions::interrupts::disable();
    loop {
        x86_64::instructions::hlt();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    serial_println!("\n[KERNEL PANIC] {}", info);
    halt_forever();
}
