use alloc::string::String;
use alloc::vec::Vec;

use crate::theme_raven::Rgb;
use crate::Canvas;

const TITLEBAR_H: usize = 26;
const PAD_X: usize = 12;
const PAD_Y: usize = 10;
const LINE_H: usize = 13;
const CHAR_W: usize = 6;
const PROMPT: &str = "skyhawk> ";

#[derive(Clone)]
struct TermLine {
    text: String,
    color: Rgb,
}

pub struct RavenTerminal {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    max_cols: usize,
    max_rows: usize,
    lines: Vec<TermLine>,
    input: String,
    stream_line: String,
    app_active: bool,
    cursor_on: bool,
}

impl RavenTerminal {
    /// Place the terminal neatly below the diagnostics card while keeping the
    /// bottom-right Raven emblem watermark unobstructed.
    pub fn new(screen_w: usize, screen_h: usize) -> Self {
        let x = 48usize.min(screen_w.saturating_sub(200));
        let y = 434usize.min(screen_h.saturating_sub(180));
        let w = screen_w.saturating_sub(x + 280).clamp(480, 900).min(screen_w.saturating_sub(x + 16));
        let h = screen_h.saturating_sub(y + 24).clamp(160, 342);

        let inner_w = w.saturating_sub(PAD_X * 2);
        let inner_h = h.saturating_sub(TITLEBAR_H + PAD_Y * 2);
        let max_cols = (inner_w / CHAR_W).max(20);
        // Reserve the final row for the active `skyhawk> ` prompt
        let max_rows = (inner_h / LINE_H).saturating_sub(1).max(4);

        let mut term = Self {
            x,
            y,
            w,
            h,
            max_cols,
            max_rows,
            lines: Vec::with_capacity(max_rows + 4),
            input: String::new(),
            stream_line: String::new(),
            app_active: false,
            cursor_on: true,
        };

        term.push_line(
            "skyhawk-sh A007 (Raven Interactive Terminal) -- IRQs & PS/2 Keyboard LIVE",
            Rgb::SKY_BLUE,
        );
        term.push_line(
            "Type 'help' for commands: ls | run | acpi | usb | hwprobe | smc | hwlog | disk",
            Rgb::TEXT_MUTED,
        );
        term
    }

    pub fn rect(&self) -> (usize, usize, usize, usize) {
        (self.x, self.y, self.w, self.h)
    }

    pub fn set_pos(&mut self, x: usize, y: usize) {
        self.x = x;
        self.y = y;
    }

    pub fn push_line(&mut self, text: &str, color: Rgb) {
        if text.is_empty() {
            self.push_single(String::new(), color);
            return;
        }
        // Soft-wrap long lines to fit cleanly inside the terminal width
        let mut remaining = text;
        while remaining.len() > self.max_cols {
            let (head, tail) = remaining.split_at(self.max_cols);
            self.push_single(String::from(head), color);
            remaining = tail;
        }
        self.push_single(String::from(remaining), color);
    }

    fn push_single(&mut self, text: String, color: Rgb) {
        if self.lines.len() >= self.max_rows {
            let excess = self.lines.len() + 1 - self.max_rows;
            self.lines.drain(0..excess);
        }
        self.lines.push(TermLine { text, color });
    }

    pub fn clear(&mut self) {
        self.lines.clear();
    }

    pub fn set_app_active(&mut self, active: bool) {
        if !active && !self.stream_line.is_empty() {
            let tail = core::mem::take(&mut self.stream_line);
            self.push_line(&tail, Rgb::SKY_BLUE);
        }
        self.app_active = active;
    }

    pub fn stream_print(&mut self, text: &str, color: Rgb) {
        for ch in text.chars() {
            match ch {
                '\r' => {}
                '\n' => {
                    let line = core::mem::take(&mut self.stream_line);
                    self.push_line(&line, color);
                }
                c if c.is_ascii() && !c.is_ascii_control() => {
                    self.stream_line.push(c);
                    if self.stream_line.len() >= self.max_cols {
                        let line = core::mem::take(&mut self.stream_line);
                        self.push_line(&line, color);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn stream_backspace(&mut self) {
        self.stream_line.pop();
    }

    pub fn push_char(&mut self, ch: char) {
        let max_input = self.max_cols.saturating_sub(PROMPT.len() + 2);
        if self.input.len() < max_input && ch.is_ascii() && !ch.is_ascii_control() {
            self.input.push(ch);
            self.cursor_on = true;
        }
    }

    pub fn backspace(&mut self) {
        self.input.pop();
        self.cursor_on = true;
    }

    pub fn clear_input(&mut self) {
        self.input.clear();
        self.cursor_on = true;
    }

    /// Tab-complete known shell commands.
    pub fn tab_complete(&mut self) {
        const COMMANDS: &[&str] = &[
            "help", "ls", "cat ", "write ", "cp ", "rm ", "run ", "ps", "cpu", "mem", "prexure ",
            "sec", "preempt", "ring3", "exe", "uptime", "ver", "mouse", "usb", "lspci", "acpi",
            "hwprobe", "smc", "hwlog", "disk", "nvme", "clear",
        ];
        if self.input.is_empty() {
            return;
        }
        for cmd in COMMANDS {
            if cmd.starts_with(self.input.as_str()) {
                self.input.clear();
                self.input.push_str(cmd);
                self.cursor_on = true;
                return;
            }
        }
    }

    /// Commit the current input line into scrollback and return the trimmed command string.
    pub fn commit_line(&mut self) -> String {
        let mut echoed = String::with_capacity(PROMPT.len() + self.input.len());
        echoed.push_str(PROMPT);
        echoed.push_str(&self.input);
        self.push_line(&echoed, Rgb::SKY_BLUE);

        let cmd = String::from(self.input.trim());
        self.input.clear();
        self.cursor_on = true;
        cmd
    }

    pub fn set_cursor(&mut self, visible: bool) -> bool {
        if self.cursor_on != visible {
            self.cursor_on = visible;
            true
        } else {
            false
        }
    }

    /// Full render of the Raven Terminal frame, focus-aware border, minimize button,
    /// scrollback, and active prompt.
    pub fn render_window(&self, canvas: &mut Canvas, focused: bool) {
        let border = if focused { Rgb::BORDER_GLOW } else { Rgb::BORDER };
        let title_col = if focused { Rgb::SKY_BLUE } else { Rgb::TEXT_MUTED };

        canvas.fill_rect(self.x, self.y, self.w, self.h, Rgb::PANEL_BG);
        canvas.draw_rect_outline(self.x, self.y, self.w, self.h, border);
        canvas.fill_rect(self.x + 1, self.y + 1, self.w - 2, TITLEBAR_H - 1, Rgb::TITLEBAR_BG);
        canvas.fill_rect(self.x + 1, self.y + TITLEBAR_H, self.w - 2, 1, border);

        canvas.draw_text(
            self.x + PAD_X,
            self.y + 9,
            "> RAVEN TERMINAL // skyhawk-sh A007",
            1,
            title_col,
        );

        let bx = self.x + self.w - 24;
        let by = self.y + 6;
        canvas.fill_rect(bx, by, 16, 14, Rgb::PANEL_BG);
        canvas.draw_rect_outline(bx, by, 16, 14, border);
        canvas.fill_rect(bx + 4, by + 9, 8, 2, title_col);

        self.render_body(canvas);
    }

    /// Redraw only the scrollback + prompt area (fast, flicker-free).
    pub fn render_body(&self, canvas: &mut Canvas) {
        let body_y = self.y + TITLEBAR_H + 1;
        let body_h = self.h.saturating_sub(TITLEBAR_H + 2);
        canvas.fill_rect(self.x + 1, body_y, self.w - 2, body_h, Rgb::PANEL_BG);

        let text_x = self.x + PAD_X;
        let mut cy = body_y + PAD_Y;

        for line in &self.lines {
            canvas.draw_text(text_x, cy, &line.text, 1, line.color);
            cy += LINE_H;
        }

        if self.app_active {
            canvas.draw_text(text_x, cy, &self.stream_line, 1, Rgb::SKY_BLUE);
            let cursor_x = text_x + self.stream_line.len() * CHAR_W;
            if cursor_x + 6 < self.x + self.w - PAD_X {
                canvas.fill_rect(cursor_x, cy, 5, 8, Rgb::BORDER_GLOW);
            }
        } else {
            self.render_prompt_line(canvas);
        }
    }

    /// Redraw only the active prompt line (used on typing & 500 ms cursor blink).
    pub fn render_prompt_line(&self, canvas: &mut Canvas) {
        let prompt_y = self.y + TITLEBAR_H + 1 + PAD_Y + self.lines.len() * LINE_H;
        canvas.fill_rect(self.x + 1, prompt_y.saturating_sub(1), self.w - 2, LINE_H, Rgb::PANEL_BG);

        let text_x = self.x + PAD_X;
        canvas.draw_text(text_x, prompt_y, PROMPT, 1, Rgb::SKY_BLUE);

        let input_x = text_x + PROMPT.len() * CHAR_W;
        canvas.draw_text(input_x, prompt_y, &self.input, 1, Rgb::TEXT_MAIN);

        if self.cursor_on {
            let cursor_x = input_x + self.input.len() * CHAR_W;
            if cursor_x + 6 < self.x + self.w - PAD_X {
                canvas.fill_rect(cursor_x, prompt_y, 5, 8, Rgb::BORDER_GLOW);
            }
        }
    }
}