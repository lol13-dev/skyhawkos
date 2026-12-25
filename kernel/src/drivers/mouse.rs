use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use spin::Mutex;
use x86_64::instructions::port::Port;

const PS2_DATA_PORT: u16 = 0x60;
const PS2_STATUS_PORT: u16 = 0x64;
const RING_SIZE: usize = 128;
const RING_MASK: usize = RING_SIZE - 1;

static PACKET_RING: [AtomicU32; RING_SIZE] = [const { AtomicU32::new(0) }; RING_SIZE];
static RING_HEAD: AtomicUsize = AtomicUsize::new(0);
static RING_TAIL: AtomicUsize = AtomicUsize::new(0);
static PKT_CYCLE: AtomicU8 = AtomicU8::new(0);
static PKT_B0: AtomicU8 = AtomicU8::new(0);
static PKT_B1: AtomicU8 = AtomicU8::new(0);
static MOUSE_PRESENT: AtomicBool = AtomicBool::new(false);
static IRQ_PACKETS: AtomicU64 = AtomicU64::new(0);
static USB_PACKETS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub struct MouseSnapshot {
    pub present: bool,
    pub x: usize,
    pub y: usize,
    pub left: bool,
    pub right: bool,
    pub middle: bool,
    pub packets: u64,
    pub usb_packets: u64,
    pub clicks: u64,
}

struct MouseState {
    x: i32,
    y: i32,
    max_x: i32,
    max_y: i32,
    buttons: u8,
    clicks: u64,
    usb_dirty: bool,
}

static MOUSE_STATE: Mutex<MouseState> = Mutex::new(MouseState {
    x: 640,
    y: 400,
    max_x: 1279,
    max_y: 799,
    buttons: 0,
    clicks: 0,
    usb_dirty: false,
});

unsafe fn wait_write() -> bool {
    let mut status = Port::<u8>::new(PS2_STATUS_PORT);
    for _ in 0..100_000 {
        let s = status.read();
        if s == 0xFF {
            return false;
        }
        if (s & 0x02) == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

unsafe fn wait_read() -> bool {
    let mut status = Port::<u8>::new(PS2_STATUS_PORT);
    for _ in 0..100_000 {
        let s = status.read();
        if s == 0xFF {
            return false;
        }
        if (s & 0x01) != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

unsafe fn write_mouse_cmd(cmd: u8) -> Option<u8> {
    if !wait_write() {
        return None;
    }
    Port::<u8>::new(PS2_STATUS_PORT).write(0xD4);
    if !wait_write() {
        return None;
    }
    Port::<u8>::new(PS2_DATA_PORT).write(cmd);
    if !wait_read() {
        return None;
    }
    Some(Port::<u8>::new(PS2_DATA_PORT).read())
}

/// Initialize the i8042 auxiliary PS/2 mouse port and unmask IRQ12.
/// Must be called with interrupts disabled (before STI).
pub fn init(screen_w: usize, screen_h: usize) -> bool {
    {
        let mut st = MOUSE_STATE.lock();
        st.max_x = screen_w.saturating_sub(1).max(1) as i32;
        st.max_y = screen_h.saturating_sub(1).max(1) as i32;
        st.x = (screen_w / 2) as i32;
        st.y = (screen_h / 2) as i32;
    }

    // SAFETY: Ring-0 i8042 initialization with bounded timeouts and floating-bus checks.
    let ok = unsafe {
        let mut status_port = Port::<u8>::new(PS2_STATUS_PORT);
        let mut data_port = Port::<u8>::new(PS2_DATA_PORT);
        if status_port.read() == 0xFF {
            crate::serial_println!(
                "[MOUSE] Legacy i8042 controller not present (0x64=0xFF); PS/2 mouse skipped"
            );
            return false;
        }
        for _ in 0..32 {
            let s = status_port.read();
            if s == 0xFF || (s & 0x01) == 0 {
                break;
            }
            let _ = data_port.read();
        }
        if !wait_write() {
            return false;
        }
        status_port.write(0xA8);
        if !wait_write() {
            return false;
        }
        status_port.write(0x20);
        if !wait_read() {
            return false;
        }
        let mut compaq = data_port.read();
        compaq |= 0x02;
        compaq &= !0x20;
        if !wait_write() {
            return false;
        }
        status_port.write(0x60);
        if !wait_write() {
            return false;
        }
        data_port.write(compaq);
        let ack_def = write_mouse_cmd(0xF6);
        let ack_en = write_mouse_cmd(0xF4);
        ack_def == Some(0xFA) && ack_en == Some(0xFA)
    };

    if ok {
        PKT_CYCLE.store(0, Ordering::Relaxed);
        MOUSE_PRESENT.store(true, Ordering::Release);
        crate::arch::x86_64::pic::unmask_irq(12);
        crate::serial_println!(
            "[MOUSE] PS/2 Mouse online (IRQ12, 3-byte packets, screen {}x{})",
            screen_w,
            screen_h
        );
    } else {
        crate::serial_println!("[MOUSE] PS/2 auxiliary device did not ACK (no PS/2 mouse)");
    }
    ok
}

/// Called directly from IRQ12 (vector 44). Strictly lock-free and allocation-free.
#[inline]
pub fn on_irq() {
    let status = unsafe { Port::<u8>::new(PS2_STATUS_PORT).read() };
    if (status & 0x01) == 0 || (status & 0x20) == 0 {
        return;
    }
    let byte = unsafe { Port::<u8>::new(PS2_DATA_PORT).read() };
    match PKT_CYCLE.load(Ordering::Relaxed) {
        0 => {
            if (byte & 0x08) == 0 {
                return;
            }
            PKT_B0.store(byte, Ordering::Relaxed);
            PKT_CYCLE.store(1, Ordering::Relaxed);
        }
        1 => {
            PKT_B1.store(byte, Ordering::Relaxed);
            PKT_CYCLE.store(2, Ordering::Relaxed);
        }
        _ => {
            PKT_CYCLE.store(0, Ordering::Relaxed);
            let b0 = PKT_B0.load(Ordering::Relaxed);
            let b1 = PKT_B1.load(Ordering::Relaxed);
            if (b0 & 0xC0) != 0 {
                return;
            }
            let packed = (b0 as u32) | ((b1 as u32) << 8) | ((byte as u32) << 16);
            let head = RING_HEAD.load(Ordering::Relaxed);
            let next = (head + 1) & RING_MASK;
            if next != RING_TAIL.load(Ordering::Acquire) {
                PACKET_RING[head].store(packed, Ordering::Relaxed);
                RING_HEAD.store(next, Ordering::Release);
            }
            IRQ_PACKETS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn pop_packet() -> Option<u32> {
    let tail = RING_TAIL.load(Ordering::Relaxed);
    if tail == RING_HEAD.load(Ordering::Acquire) {
        return None;
    }
    let pkt = PACKET_RING[tail].load(Ordering::Relaxed);
    RING_TAIL.store((tail + 1) & RING_MASK, Ordering::Release);
    Some(pkt)
}

/// Inject a USB xHCI HID Boot Mouse report (`dx`: right+, `dy`: down+, `buttons`: bit0=L, bit1=R, bit2=M).
pub fn push_usb_report(dx: i32, dy: i32, buttons: u8) {
    let mut st = MOUSE_STATE.lock();
    st.x = (st.x + dx).clamp(0, st.max_x);
    st.y = (st.y + dy).clamp(0, st.max_y);

    let new_buttons = buttons & 0x07;
    if (new_buttons & 0x01) != 0 && (st.buttons & 0x01) == 0 {
        st.clicks = st.clicks.saturating_add(1);
    }
    st.buttons = new_buttons;
    st.usb_dirty = true;
    USB_PACKETS.fetch_add(1, Ordering::Relaxed);
}

pub fn poll_update() -> Option<MouseSnapshot> {
    let mut updated = false;
    let mut st = MOUSE_STATE.lock();

    if st.usb_dirty {
        st.usb_dirty = false;
        updated = true;
    }

    while let Some(pkt) = pop_packet() {
        let b0 = (pkt & 0xFF) as u8;
        let b1 = ((pkt >> 8) & 0xFF) as u8;
        let b2 = ((pkt >> 16) & 0xFF) as u8;
        let mut dx = b1 as i32;
        if (b0 & 0x10) != 0 {
            dx |= !0xFF;
        }
        let mut dy = b2 as i32;
        if (b0 & 0x20) != 0 {
            dy |= !0xFF;
        }
        st.x = (st.x + dx).clamp(0, st.max_x);
        st.y = (st.y - dy).clamp(0, st.max_y);
        let new_buttons = b0 & 0x07;
        if (new_buttons & 0x01) != 0 && (st.buttons & 0x01) == 0 {
            st.clicks = st.clicks.saturating_add(1);
        }
        st.buttons = new_buttons;
        updated = true;
    }

    if !updated {
        return None;
    }

    let usb_pkts = USB_PACKETS.load(Ordering::Relaxed);
    Some(MouseSnapshot {
        present: MOUSE_PRESENT.load(Ordering::Acquire) || usb_pkts > 0,
        x: st.x as usize,
        y: st.y as usize,
        left: (st.buttons & 0x01) != 0,
        right: (st.buttons & 0x02) != 0,
        middle: (st.buttons & 0x04) != 0,
        packets: IRQ_PACKETS.load(Ordering::Relaxed),
        usb_packets: usb_pkts,
        clicks: st.clicks,
    })
}

fn snapshot_locked(st: &MouseState) -> MouseSnapshot {
    let usb_pkts = USB_PACKETS.load(Ordering::Relaxed);
    MouseSnapshot {
        present: MOUSE_PRESENT.load(Ordering::Acquire) || usb_pkts > 0,
        x: st.x as usize,
        y: st.y as usize,
        left: (st.buttons & 0x01) != 0,
        right: (st.buttons & 0x02) != 0,
        middle: (st.buttons & 0x04) != 0,
        packets: IRQ_PACKETS.load(Ordering::Relaxed),
        usb_packets: usb_pkts,
        clicks: st.clicks,
    }
}

pub fn snapshot() -> MouseSnapshot {
    snapshot_locked(&MOUSE_STATE.lock())
}
