use core::fmt::{self, Write};
use spin::Mutex;
use x86_64::instructions::port::Port;

const COM1_BASE: u16 = 0x3F8;
const TX_SPIN_LIMIT: usize = 10_000;

pub struct SerialPort {
    base: u16,
    present: bool,
}

impl SerialPort {
    pub const fn new(base: u16) -> Self {
        Self {
            base,
            present: false,
        }
    }

    /// Initialize 16550 UART at 115200 baud, 8N1, FIFO enabled.
    /// Probes the scratch register to safely detect absent hardware on bare-metal laptops.
    pub fn init(&mut self) {
        // SAFETY: Port I/O to standard legacy COM1 registers during ring-0 kernel init.
        unsafe {
            let mut ier = Port::<u8>::new(self.base + 1);
            let mut fcr = Port::<u8>::new(self.base + 2);
            let mut lcr = Port::<u8>::new(self.base + 3);
            let mut mcr = Port::<u8>::new(self.base + 4);
            let mut scr = Port::<u8>::new(self.base + 7);
            let mut data = Port::<u8>::new(self.base);

            // Detect floating bus (0xFF on MacBooks without legacy Super I/O UART)
            scr.write(0x5A);
            if scr.read() != 0x5A {
                self.present = false;
                return;
            }

            ier.write(0x00); // Disable all interrupts
            lcr.write(0x80); // Enable DLAB (set baud rate divisor)
            data.write(0x01); // Divisor low byte: 115200 baud
            ier.write(0x00); // Divisor high byte
            lcr.write(0x03); // 8 bits, no parity, one stop bit (8N1)
            fcr.write(0xC7); // Enable FIFO, clear queues, 14-byte threshold
            mcr.write(0x0B); // IRQs enabled, RTS/DSR set

            self.present = true;
        }
    }

    #[inline]
    fn is_tx_empty(&self) -> bool {
        // SAFETY: Reading Line Status Register (LSR) on verified COM1 port.
        unsafe {
            let mut lsr = Port::<u8>::new(self.base + 5);
            let status = lsr.read();
            status != 0xFF && (status & 0x20) != 0
        }
    }

    pub fn write_byte(&self, byte: u8) {
        if !self.present {
            return;
        }

        let mut spins = 0usize;
        while !self.is_tx_empty() {
            spins += 1;
            if spins >= TX_SPIN_LIMIT {
                return;
            }
            core::hint::spin_loop();
        }

        // SAFETY: Transmitter Holding Register is ready (or bounded timeout bypassed).
        unsafe {
            let mut data = Port::<u8>::new(self.base);
            data.write(byte);
        }
    }

    pub fn write_str_raw(&self, s: &str) {
        if !self.present {
            return;
        }
        for b in s.bytes() {
            if b == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(b);
        }
    }
}

impl Write for SerialPort {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_str_raw(s);
        Ok(())
    }
}

pub static SERIAL1: Mutex<SerialPort> = Mutex::new(SerialPort::new(COM1_BASE));

pub fn init() {
    SERIAL1.lock().init();
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments<'_>) {
    let mut port = SERIAL1.lock();
    let _ = port.write_fmt(args);
}

#[macro_export]
macro_rules! serial_print {
    ($($arg:tt)*) => {$crate::serial::_print(format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! serial_println {
    () => ($crate::serial_print!("\n"));
    ($fmt:expr) => ($crate::serial_print!(concat!($fmt, "\n")));
    ($fmt:expr, $($arg:tt)*) => ($crate::serial_print!(concat!($fmt, "\n"), $($arg)*));
}