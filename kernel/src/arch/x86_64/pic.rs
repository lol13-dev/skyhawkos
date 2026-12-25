use core::sync::atomic::{AtomicU64, Ordering};
use x86_64::instructions::port::Port;

const PIC1_CMD: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_CMD: u16 = 0xA0;
const PIC2_DATA: u16 = 0xA1;

const PIC_EOI: u8 = 0x20;
const PIC_READ_ISR: u8 = 0x0B;

const ICW1_INIT: u8 = 0x10;
const ICW1_ICW4: u8 = 0x01;
const ICW4_8086: u8 = 0x01;

pub const PIC1_OFFSET: u8 = 32;
pub const PIC2_OFFSET: u8 = 40;

const PIT_CH0_DATA: u16 = 0x40;
const PIT_CMD: u16 = 0x43;
const PIT_BASE_HZ: u32 = 1_193_182;
pub const PIT_HZ: u64 = 100;

static TICKS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn io_wait() {
    unsafe {
        Port::<u8>::new(0x80).write(0);
    }
}

pub fn init() {
    unsafe {
        let mut p1_cmd = Port::<u8>::new(PIC1_CMD);
        let mut p1_data = Port::<u8>::new(PIC1_DATA);
        let mut p2_cmd = Port::<u8>::new(PIC2_CMD);
        let mut p2_data = Port::<u8>::new(PIC2_DATA);

        p1_cmd.write(ICW1_INIT | ICW1_ICW4);
        io_wait();
        p2_cmd.write(ICW1_INIT | ICW1_ICW4);
        io_wait();

        p1_data.write(PIC1_OFFSET);
        io_wait();
        p2_data.write(PIC2_OFFSET);
        io_wait();

        p1_data.write(0x04);
        io_wait();
        p2_data.write(0x02);
        io_wait();

        p1_data.write(ICW4_8086);
        io_wait();
        p2_data.write(ICW4_8086);
        io_wait();

        p1_data.write(!(0x01 | 0x02 | 0x04));
        io_wait();
        p2_data.write(0xFF);
        io_wait();

        let divisor = (PIT_BASE_HZ / PIT_HZ as u32) as u16;
        Port::<u8>::new(PIT_CMD).write(0x34);
        io_wait();
        let mut ch0 = Port::<u8>::new(PIT_CH0_DATA);
        ch0.write((divisor & 0xFF) as u8);
        io_wait();
        ch0.write((divisor >> 8) as u8);
    }

    crate::serial_println!(
        "[PIC ] 8259 PIC remapped (vectors {}..{}) + PIT {} Hz timer armed",
        PIC1_OFFSET,
        PIC2_OFFSET + 7,
        PIT_HZ
    );
}

/// Unmask a specific hardware IRQ line (0..15) on the Master or Slave 8259 PIC.
pub fn unmask_irq(irq: u8) {
    if irq >= 16 {
        return;
    }
    // SAFETY: Standard ring-0 IMR read-modify-write on 8259 PIC data ports.
    unsafe {
        if irq < 8 {
            let mut port = Port::<u8>::new(PIC1_DATA);
            let mask = port.read();
            port.write(mask & !(1u8 << irq));
        } else {
            let mut port = Port::<u8>::new(PIC2_DATA);
            let mask = port.read();
            port.write(mask & !(1u8 << (irq - 8)));
            let mut p1 = Port::<u8>::new(PIC1_DATA);
            let m1 = p1.read();
            p1.write(m1 & !(1u8 << 2));
        }
    }
}

pub fn is_spurious_irq(irq: u8) -> bool {
    unsafe {
        if irq == 7 {
            let mut p1 = Port::<u8>::new(PIC1_CMD);
            p1.write(PIC_READ_ISR);
            return (p1.read() & 0x80) == 0;
        }
        if irq == 15 {
            let mut p2 = Port::<u8>::new(PIC2_CMD);
            p2.write(PIC_READ_ISR);
            if (p2.read() & 0x80) == 0 {
                Port::<u8>::new(PIC1_CMD).write(PIC_EOI);
                return true;
            }
        }
    }
    false
}

#[inline]
pub fn send_eoi(irq: u8) {
    unsafe {
        if irq >= 8 {
            Port::<u8>::new(PIC2_CMD).write(PIC_EOI);
        }
        Port::<u8>::new(PIC1_CMD).write(PIC_EOI);
    }
}

#[inline]
pub fn on_timer_tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

#[allow(dead_code)]
#[inline]
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

#[inline]
pub fn uptime_secs() -> u64 {
    TICKS.load(Ordering::Relaxed) / PIT_HZ
}

#[allow(dead_code)]
#[inline]
pub fn uptime_ms() -> u64 {
    TICKS.load(Ordering::Relaxed) * (1_000 / PIT_HZ)
}
