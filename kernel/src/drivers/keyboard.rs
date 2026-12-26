use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use spin::Mutex;
use x86_64::instructions::port::Port;

const PS2_DATA_PORT: u16 = 0x60;
const PS2_STATUS_PORT: u16 = 0x64;

const RING_SIZE: usize = 256;
const RING_MASK: usize = RING_SIZE - 1;

// Lock-free SPSC scancode ring buffer (IRQ1 producer -> main loop consumer)
static SCANCODE_RING: [AtomicU8; RING_SIZE] = [const { AtomicU8::new(0) }; RING_SIZE];
static RING_HEAD: AtomicUsize = AtomicUsize::new(0);
static RING_TAIL: AtomicUsize = AtomicUsize::new(0);
static KBD_STATE: Mutex<KeyboardState> = Mutex::new(KeyboardState::new());
static USB_KEY_QUEUE: Mutex<VecDeque<KeyEvent>> = Mutex::new(VecDeque::new());

/// Inject a decoded `KeyEvent` from the USB xHCI HID keyboard driver.
pub fn push_usb_event(ev: KeyEvent) {
    let mut q = USB_KEY_QUEUE.lock();
    if q.len() < 128 {
        q.push_back(ev);
    }
}

/// Drain PS/2 scancodes and poll USB xHCI HID keyboard reports into a unified `KeyEvent` stream.
pub fn poll_event() -> Option<KeyEvent> {
    crate::drivers::xhci::poll();
    if let Some(ev) = USB_KEY_QUEUE.lock().pop_front() {
        return Some(ev);
    }
    KBD_STATE.lock().poll_event()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyEvent {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Escape,
}

/// Probe the i8042 PS/2 controller and drain any stale firmware bytes.
/// Returns `false` cleanly on floating buses (e.g. modern MacBooks without legacy i8042).
pub fn init() -> bool {
    // SAFETY: Reading legacy PS/2 status/data ports in ring 0 with bounded loop.
    unsafe {
        let mut status_port = Port::<u8>::new(PS2_STATUS_PORT);
        let mut data_port = Port::<u8>::new(PS2_DATA_PORT);

        let st = status_port.read();
        if st == 0xFF {
            crate::serial_println!("[KBD ] Legacy i8042 PS/2 controller not present (0x64=0xFF)");
            return false;
        }

        // Flush up to 32 stale bytes left over from UEFI/OVMF boot menu
        for _ in 0..32 {
            let s = status_port.read();
            if s == 0xFF || (s & 0x01) == 0 {
                break;
            }
            let _ = data_port.read();
        }
    }

    crate::serial_println!("[KBD ] PS/2 Keyboard driver online (IRQ1, Scancode Set 1)");
    true
}

/// Called directly from IRQ1 (vector 33). Strictly lock-free and allocation-free.
#[inline]
pub fn on_irq() {
    // SAFETY: Verify output buffer is ready and belongs to the keyboard (not AUX/mouse).
    let status = unsafe { Port::<u8>::new(PS2_STATUS_PORT).read() };
    if (status & 0x01) == 0 || (status & 0x20) != 0 {
        return;
    }
    let scancode = unsafe { Port::<u8>::new(PS2_DATA_PORT).read() };

    let head = RING_HEAD.load(Ordering::Relaxed);
    let next = (head + 1) & RING_MASK;
    if next != RING_TAIL.load(Ordering::Acquire) {
        SCANCODE_RING[head].store(scancode, Ordering::Relaxed);
        RING_HEAD.store(next, Ordering::Release);
    }
}

fn pop_scancode() -> Option<u8> {
    let tail = RING_TAIL.load(Ordering::Relaxed);
    if tail == RING_HEAD.load(Ordering::Acquire) {
        return None;
    }
    let sc = SCANCODE_RING[tail].load(Ordering::Relaxed);
    RING_TAIL.store((tail + 1) & RING_MASK, Ordering::Release);
    Some(sc)
}

pub struct KeyboardState {
    lshift: bool,
    rshift: bool,
    lctrl: bool,
    rctrl: bool,
    lalt: bool,
    ralt: bool,
    caps_lock: bool,
    extended: bool,
}

impl KeyboardState {
    pub const fn new() -> Self {
        Self {
            lshift: false,
            rshift: false,
            lctrl: false,
            rctrl: false,
            lalt: false,
            ralt: false,
            caps_lock: false,
            extended: false,
        }
    }

    #[inline]
    fn shift_active(&self) -> bool {
        self.lshift || self.rshift
    }

    #[inline]
    fn ctrl_or_alt_active(&self) -> bool {
        self.lctrl || self.rctrl || self.lalt || self.ralt
    }

    /// Drain raw scancodes until a decoded `KeyEvent` is available or the buffer is empty.
    pub fn poll_event(&mut self) -> Option<KeyEvent> {
        while let Some(sc) = pop_scancode() {
            if sc == 0xE0 {
                self.extended = true;
                continue;
            }

            if self.extended {
                self.extended = false;
                let released = (sc & 0x80) != 0;
                match sc & 0x7F {
                    0x1D => self.rctrl = !released,
                    0x38 => self.ralt = !released,
                    _ => {}
                }
                continue;
            }

            // Key release (break code = make code | 0x80)
            if (sc & 0x80) != 0 {
                match sc & 0x7F {
                    0x2A => self.lshift = false,
                    0x36 => self.rshift = false,
                    0x1D => self.lctrl = false,
                    0x38 => self.lalt = false,
                    _ => {}
                }
                continue;
            }

            // Modifier press
            match sc {
                0x2A => {
                    self.lshift = true;
                    continue;
                }
                0x36 => {
                    self.rshift = true;
                    continue;
                }
                0x1D => {
                    self.lctrl = true;
                    continue;
                }
                0x38 => {
                    self.lalt = true;
                    continue;
                }
                0x3A => {
                    self.caps_lock = !self.caps_lock;
                    continue;
                }
                _ => {}
            }

            if self.ctrl_or_alt_active() {
                continue;
            }

            match sc {
                0x01 => return Some(KeyEvent::Escape),
                0x0E => return Some(KeyEvent::Backspace),
                0x0F => return Some(KeyEvent::Tab),
                0x1C => return Some(KeyEvent::Enter),
                _ => {}
            }

            if let Some(ch) = decode_us_qwerty(sc, self.shift_active(), self.caps_lock) {
                return Some(KeyEvent::Char(ch));
            }
        }
        None
    }
}

fn decode_us_qwerty(sc: u8, shift: bool, caps: bool) -> Option<char> {
    let alpha_upper = shift ^ caps;
    let c = match sc {
        // Number row
        0x29 => {
            if shift {
                '~'
            } else {
                '`'
            }
        }
        0x02 => {
            if shift {
                '!'
            } else {
                '1'
            }
        }
        0x03 => {
            if shift {
                '@'
            } else {
                '2'
            }
        }
        0x04 => {
            if shift {
                '#'
            } else {
                '3'
            }
        }
        0x05 => {
            if shift {
                '$'
            } else {
                '4'
            }
        }
        0x06 => {
            if shift {
                '%'
            } else {
                '5'
            }
        }
        0x07 => {
            if shift {
                '^'
            } else {
                '6'
            }
        }
        0x08 => {
            if shift {
                '&'
            } else {
                '7'
            }
        }
        0x09 => {
            if shift {
                '*'
            } else {
                '8'
            }
        }
        0x0A => {
            if shift {
                '('
            } else {
                '9'
            }
        }
        0x0B => {
            if shift {
                ')'
            } else {
                '0'
            }
        }
        0x0C => {
            if shift {
                '_'
            } else {
                '-'
            }
        }
        0x0D => {
            if shift {
                '+'
            } else {
                '='
            }
        }

        // Top letter row
        0x10 => {
            if alpha_upper {
                'Q'
            } else {
                'q'
            }
        }
        0x11 => {
            if alpha_upper {
                'W'
            } else {
                'w'
            }
        }
        0x12 => {
            if alpha_upper {
                'E'
            } else {
                'e'
            }
        }
        0x13 => {
            if alpha_upper {
                'R'
            } else {
                'r'
            }
        }
        0x14 => {
            if alpha_upper {
                'T'
            } else {
                't'
            }
        }
        0x15 => {
            if alpha_upper {
                'Y'
            } else {
                'y'
            }
        }
        0x16 => {
            if alpha_upper {
                'U'
            } else {
                'u'
            }
        }
        0x17 => {
            if alpha_upper {
                'I'
            } else {
                'i'
            }
        }
        0x18 => {
            if alpha_upper {
                'O'
            } else {
                'o'
            }
        }
        0x19 => {
            if alpha_upper {
                'P'
            } else {
                'p'
            }
        }
        0x1A => {
            if shift {
                '{'
            } else {
                '['
            }
        }
        0x1B => {
            if shift {
                '}'
            } else {
                ']'
            }
        }
        0x2B => {
            if shift {
                '|'
            } else {
                '\\'
            }
        }

        // Home row
        0x1E => {
            if alpha_upper {
                'A'
            } else {
                'a'
            }
        }
        0x1F => {
            if alpha_upper {
                'S'
            } else {
                's'
            }
        }
        0x20 => {
            if alpha_upper {
                'D'
            } else {
                'd'
            }
        }
        0x21 => {
            if alpha_upper {
                'F'
            } else {
                'f'
            }
        }
        0x22 => {
            if alpha_upper {
                'G'
            } else {
                'g'
            }
        }
        0x23 => {
            if alpha_upper {
                'H'
            } else {
                'h'
            }
        }
        0x24 => {
            if alpha_upper {
                'J'
            } else {
                'j'
            }
        }
        0x25 => {
            if alpha_upper {
                'K'
            } else {
                'k'
            }
        }
        0x26 => {
            if alpha_upper {
                'L'
            } else {
                'l'
            }
        }
        0x27 => {
            if shift {
                ':'
            } else {
                ';'
            }
        }
        0x28 => {
            if shift {
                '"'
            } else {
                '\''
            }
        }

        // Bottom row
        0x2C => {
            if alpha_upper {
                'Z'
            } else {
                'z'
            }
        }
        0x2D => {
            if alpha_upper {
                'X'
            } else {
                'x'
            }
        }
        0x2E => {
            if alpha_upper {
                'C'
            } else {
                'c'
            }
        }
        0x2F => {
            if alpha_upper {
                'V'
            } else {
                'v'
            }
        }
        0x30 => {
            if alpha_upper {
                'B'
            } else {
                'b'
            }
        }
        0x31 => {
            if alpha_upper {
                'N'
            } else {
                'n'
            }
        }
        0x32 => {
            if alpha_upper {
                'M'
            } else {
                'm'
            }
        }
        0x33 => {
            if shift {
                '<'
            } else {
                ','
            }
        }
        0x34 => {
            if shift {
                '>'
            } else {
                '.'
            }
        }
        0x35 => {
            if shift {
                '?'
            } else {
                '/'
            }
        }
        0x39 => ' ',
        _ => return None,
    };
    Some(c)
}
