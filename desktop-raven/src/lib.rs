#![no_std]

extern crate alloc;

pub mod compositor;
pub mod terminal;
pub mod theme_raven;
pub mod topbar;

use alloc::vec::Vec;
use theme_raven::Rgb;

const CURSOR_W: usize = 12;
const CURSOR_H: usize = 18;
/// Keep RAM double-buffering below the kernel heap budget on Retina/4K displays.
const MAX_BACKBUF_PIXELS: usize = 1_536_000;

const CURSOR_SPRITE: [&[u8; CURSOR_W]; CURSOR_H] = [
    b"#...........",
    b"##..........",
    b"#W#.........",
    b"#WW#........",
    b"#WBW#.......",
    b"#WBBW#......",
    b"#WBBBW#.....",
    b"#WBBBBW#....",
    b"#WBBBBBW#...",
    b"#WBBBBBBW#..",
    b"#WBBBBBBBW#.",
    b"#WBBBB#####.",
    b"#WBB#W#.....",
    b"#WB#.#W#....",
    b"#W#..#W#....",
    b"##....#W#...",
    b"#.....#W#...",
    b".......##...",
];

#[derive(Clone, Copy)]
pub struct FramebufferInfo {
    pub addr: *mut u8,
    pub width: usize,
    pub height: usize,
    pub pitch: usize,
    pub bpp: u16,
    pub red_shift: u8,
    pub green_shift: u8,
    pub blue_shift: u8,
}

pub struct Canvas {
    fb: FramebufferInfo,
    backbuf: Vec<u32>,
    wallpaper: Vec<u32>,
    dirty: Option<(usize, usize, usize, usize)>,
    cursor: Option<(usize, usize)>,
    prev_cursor: Option<(usize, usize)>,
}

impl Canvas {
    pub fn new(fb: FramebufferInfo) -> Self {
        let mut backbuf = Vec::new();
        if fb.bpp == 32 && fb.width > 0 && fb.height > 0 {
            let total = fb.width.saturating_mul(fb.height);
            if total <= MAX_BACKBUF_PIXELS && backbuf.try_reserve_exact(total).is_ok() {
                backbuf.resize(total, 0u32);
                // SAFETY: Row-by-row copy bounded by Limine GOP dimensions & pitch.
                unsafe {
                    for y in 0..fb.height {
                        let src = fb.addr.add(y * fb.pitch) as *const u32;
                        let dst = backbuf.as_mut_ptr().add(y * fb.width);
                        core::ptr::copy_nonoverlapping(src, dst, fb.width);
                    }
                }
            }
        }
        Self {
            fb,
            backbuf,
            wallpaper: Vec::new(),
            dirty: None,
            cursor: None,
            prev_cursor: None,
        }
    }

    #[inline]
    pub const fn width(&self) -> usize {
        self.fb.width
    }

    #[inline]
    pub const fn height(&self) -> usize {
        self.fb.height
    }

    /// Pre-render the Sky Blue -> Obsidian Black diagonal gradient and bottom-right
    /// Raven watermark into a cached RAM buffer for flicker-free window dragging.
    pub fn init_raven_wallpaper(&mut self) {
        if self.backbuf.is_empty()
            || self.fb.bpp != 32
            || self.fb.width == 0
            || self.fb.height == 0
        {
            self.clear_to_wallpaper();
            return;
        }
        let w = self.fb.width;
        let h = self.fb.height;
        let total = w.saturating_mul(h);
        let mut wp = Vec::new();
        if total > MAX_BACKBUF_PIXELS || wp.try_reserve_exact(total).is_err() {
            self.clear_to_wallpaper();
            return;
        }
        wp.resize(total, 0u32);

        for y in 0..h {
            let ty = ((h - 1 - y) * 255) / h.max(1);
            let row_base = y * w;
            for x in 0..w {
                let tx = (x * 255) / w.max(1);
                let t = (tx * 145 + ty * 110) / 255;
                let s = (t * t) / 255;
                let r = (9 + ((56 - 9) * s) / 255) as u8;
                let g = (13 + ((189 - 13) * s) / 255) as u8;
                let b = (22 + ((248 - 22) * s) / 255) as u8;
                wp[row_base + x] = self.pack(Rgb::new(r, g, b));
            }
        }

        const ICON: [u16; 7] = [
            0b000111000,
            0b001111110,
            0b011110111,
            0b111111100,
            0b011111000,
            0b001110000,
            0b011001100,
        ];
        let scale = 22usize;
        let icon_w = 9 * scale;
        let icon_h = 7 * scale;
        if w > icon_w + 36 && h > icon_h + 28 {
            let ox = w - icon_w - 36;
            let oy = h - icon_h - 28;
            let wm = self.pack(Rgb::new(15, 45, 74));
            for (r, &bits) in ICON.iter().enumerate() {
                for c in 0..9usize {
                    if (bits & (1 << (8 - c))) != 0 {
                        let rx0 = ox + c * scale;
                        let ry0 = oy + r * scale;
                        for py in ry0..(ry0 + scale).min(h) {
                            let start = py * w + rx0;
                            let end = py * w + (rx0 + scale).min(w);
                            wp[start..end].fill(wm);
                        }
                    }
                }
            }
        }

        self.wallpaper = wp;
        self.clear_to_wallpaper();
    }

    /// Copy the cached Raven wallpaper into the RAM backbuffer and mark full screen dirty.
    pub fn clear_to_wallpaper(&mut self) {
        if !self.wallpaper.is_empty() && self.wallpaper.len() == self.backbuf.len() {
            self.backbuf.copy_from_slice(&self.wallpaper);
            self.mark_dirty(0, 0, self.fb.width, self.fb.height);
            return;
        }
        // Direct-VRAM fallback for high-res Retina / 4K screens exceeding RAM backbuffer budget.
        let w = self.fb.width;
        let h = self.fb.height;
        for y in (0..h).step_by(8) {
            let t = ((h.saturating_sub(1 + y)) * 255) / h.max(1);
            let s = (t * t) / 255;
            let col = Rgb::new(
                (9 + ((30 - 9) * s) / 255) as u8,
                (13 + ((98 - 13) * s) / 255) as u8,
                (22 + ((148 - 22) * s) / 255) as u8,
            );
            self.fill_rect(0, y, w, 8.min(h - y), col);
        }
    }

    #[inline]
    fn pack(&self, c: Rgb) -> u32 {
        ((c.r as u32) << self.fb.red_shift)
            | ((c.g as u32) << self.fb.green_shift)
            | ((c.b as u32) << self.fb.blue_shift)
    }

    #[inline]
    fn mark_dirty(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        self.dirty = match self.dirty {
            Some((dx0, dy0, dx1, dy1)) => {
                Some((dx0.min(x0), dy0.min(y0), dx1.max(x1), dy1.max(y1)))
            }
            None => Some((x0, y0, x1, y1)),
        };
    }

    #[inline]
    pub fn set_cursor(&mut self, x: usize, y: usize) {
        if self.fb.width == 0 || self.fb.height == 0 {
            return;
        }
        self.cursor = Some((x.min(self.fb.width - 1), y.min(self.fb.height - 1)));
    }

    #[inline]
    pub fn put_pixel(&mut self, x: usize, y: usize, color: Rgb) {
        if x >= self.fb.width || y >= self.fb.height || self.fb.bpp < 24 {
            return;
        }
        let bpp_bytes = (self.fb.bpp as usize) / 8;
        let offset = y * self.fb.pitch + x * bpp_bytes;
        let packed = self.pack(color);

        if !self.backbuf.is_empty() {
            self.backbuf[y * self.fb.width + x] = packed;
            self.mark_dirty(x, y, x + 1, y + 1);
            return;
        }

        // SAFETY: Coordinates are bounds-checked against Limine GOP framebuffer dimensions.
        unsafe {
            let dst = self.fb.addr.add(offset);
            if bpp_bytes == 4 {
                *(dst as *mut u32) = packed;
            } else {
                *dst = (packed & 0xFF) as u8;
                *dst.add(1) = ((packed >> 8) & 0xFF) as u8;
                *dst.add(2) = ((packed >> 16) & 0xFF) as u8;
            }
        }
    }

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: Rgb) {
        let x_end = x.saturating_add(w).min(self.fb.width);
        let y_end = y.saturating_add(h).min(self.fb.height);
        if x >= x_end || y >= y_end || self.fb.bpp < 24 {
            return;
        }

        if !self.backbuf.is_empty() {
            let packed = self.pack(color);
            for py in y..y_end {
                let row_start = py * self.fb.width + x;
                let row_end = py * self.fb.width + x_end;
                self.backbuf[row_start..row_end].fill(packed);
            }
            self.mark_dirty(x, y, x_end, y_end);
            return;
        }

        if self.fb.bpp == 32 {
            let packed = self.pack(color);
            for py in y..y_end {
                let row_ptr = unsafe { self.fb.addr.add(py * self.fb.pitch) as *mut u32 };
                for px in x..x_end {
                    unsafe {
                        *row_ptr.add(px) = packed;
                    }
                }
            }
        } else {
            for py in y..y_end {
                for px in x..x_end {
                    self.put_pixel(px, py, color);
                }
            }
        }
    }

    fn blit_rect_to_vram(&self, x0: usize, y0: usize, x1: usize, y1: usize) {
        if self.backbuf.is_empty() {
            return;
        }
        let cx0 = x0.min(self.fb.width);
        let cy0 = y0.min(self.fb.height);
        let cx1 = x1.min(self.fb.width);
        let cy1 = y1.min(self.fb.height);
        if cx0 >= cx1 || cy0 >= cy1 {
            return;
        }
        let copy_w = cx1 - cx0;
        unsafe {
            for py in cy0..cy1 {
                let src = self.backbuf.as_ptr().add(py * self.fb.width + cx0);
                let dst = (self.fb.addr.add(py * self.fb.pitch) as *mut u32).add(cx0);
                core::ptr::copy_nonoverlapping(src, dst, copy_w);
            }
        }
    }

    fn draw_cursor_vram(&self, cx: usize, cy: usize) {
        if self.fb.bpp != 32 {
            return;
        }
        let outline = self.pack(Rgb::OBSIDIAN);
        let core_col = self.pack(Rgb::TEXT_MAIN);
        let accent = self.pack(Rgb::SKY_BLUE);
        for (ry, row) in CURSOR_SPRITE.iter().enumerate() {
            let py = cy + ry;
            if py >= self.fb.height {
                break;
            }
            let row_ptr = unsafe { self.fb.addr.add(py * self.fb.pitch) as *mut u32 };
            for (rx, &ch) in row.iter().enumerate() {
                let px = cx + rx;
                if px >= self.fb.width {
                    break;
                }
                let packed = match ch {
                    b'#' => outline,
                    b'W' => core_col,
                    b'B' => accent,
                    _ => continue,
                };
                unsafe {
                    *row_ptr.add(px) = packed;
                }
            }
        }
    }

    pub fn present(&mut self) {
        if self.backbuf.is_empty() {
            if let Some((nx, ny)) = self.cursor {
                self.draw_cursor_vram(nx, ny);
                self.prev_cursor = self.cursor;
            }
            return;
        }
        let cursor_moved = self.cursor != self.prev_cursor;
        let dirty_rect = self.dirty.take();
        if dirty_rect.is_none() && !cursor_moved {
            return;
        }
        if cursor_moved {
            if let Some((ox, oy)) = self.prev_cursor {
                self.blit_rect_to_vram(ox, oy, ox + CURSOR_W, oy + CURSOR_H);
            }
        }
        if let Some((x0, y0, x1, y1)) = dirty_rect {
            self.blit_rect_to_vram(x0, y0, x1, y1);
        }
        if let Some((nx, ny)) = self.cursor {
            self.draw_cursor_vram(nx, ny);
        }
        self.prev_cursor = self.cursor;
    }

    pub fn draw_rect_outline(&mut self, x: usize, y: usize, w: usize, h: usize, color: Rgb) {
        if w == 0 || h == 0 {
            return;
        }
        self.fill_rect(x, y, w, 1, color);
        self.fill_rect(x, y + h - 1, w, 1, color);
        self.fill_rect(x, y, 1, h, color);
        self.fill_rect(x + w - 1, y, 1, h, color);
    }

    pub fn draw_char(&mut self, x: usize, y: usize, ch: char, scale: usize, color: Rgb) {
        let glyph = glyph_5x7(ch);
        let s = scale.max(1);
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..5usize {
                if (bits & (1 << (4 - col))) != 0 {
                    self.fill_rect(x + col * s, y + row * s, s, s, color);
                }
            }
        }
    }

    pub fn draw_text(&mut self, x: usize, y: usize, text: &str, scale: usize, color: Rgb) {
        let step = 6 * scale.max(1);
        let mut cx = x;
        for ch in text.chars() {
            if cx + step > self.fb.width {
                break;
            }
            self.draw_char(cx, y, ch, scale, color);
            cx += step;
        }
    }

    /// Draw a small geometric Raven silhouette icon (9x7 scaled pixels).
    pub fn draw_raven_icon(&mut self, x: usize, y: usize, scale: usize, color: Rgb) {
        const ICON: [u16; 7] = [
            0b000111000,
            0b001111110,
            0b011110111,
            0b111111100,
            0b011111000,
            0b001110000,
            0b011001100,
        ];
        let s = scale.max(1);
        for (r, &bits) in ICON.iter().enumerate() {
            for c in 0..9usize {
                if (bits & (1 << (8 - c))) != 0 {
                    self.fill_rect(x + c * s, y + r * s, s, s, color);
                }
            }
        }
    }
}

/// Complete 5x7 printable ASCII bitmap font (`0x20..=0x7E`).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        '$' => [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        '\'' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],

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

        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        ';' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x04, 0x08],
        '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '>' => [0x10, 0x08, 0x04, 0x02, 0x04, 0x08, 0x10],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],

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

        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        '\\' => [0x10, 0x08, 0x08, 0x04, 0x02, 0x02, 0x01],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '^' => [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '`' => [0x08, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],

        'a' => [0x00, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F],
        'b' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x1E],
        'c' => [0x00, 0x00, 0x0E, 0x10, 0x10, 0x11, 0x0E],
        'd' => [0x01, 0x01, 0x0F, 0x11, 0x11, 0x11, 0x0F],
        'e' => [0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E],
        'f' => [0x06, 0x08, 0x1E, 0x08, 0x08, 0x08, 0x08],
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
        't' => [0x08, 0x08, 0x1E, 0x08, 0x08, 0x09, 0x06],
        'u' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0D],
        'v' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'w' => [0x00, 0x00, 0x11, 0x11, 0x15, 0x15, 0x0A],
        'x' => [0x00, 0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11],
        'y' => [0x00, 0x00, 0x11, 0x11, 0x0F, 0x01, 0x0E],
        'z' => [0x00, 0x00, 0x1F, 0x02, 0x04, 0x08, 0x1F],

        '{' => [0x02, 0x04, 0x04, 0x08, 0x04, 0x04, 0x02],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        '}' => [0x08, 0x04, 0x04, 0x02, 0x04, 0x04, 0x08],
        '~' => [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00],
        _ => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
    }
}