use alloc::vec::Vec;
use spin::Mutex;
use x86_64::instructions::port::Port;

const PCI_CONFIG_ADDR: u16 = 0xCF8;
const PCI_CONFIG_DATA: u16 = 0xCFC;

#[derive(Clone, Copy, Debug)]
pub struct PciDevice {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub header_type: u8,
    pub irq_line: u8,
    pub bar0: u32,
    pub bar5: u32,
}

impl PciDevice {
    #[inline]
    pub const fn is_ahci(&self) -> bool {
        self.class_code == 0x01 && self.subclass == 0x06 && self.prog_if == 0x01
    }

    #[inline]
    pub const fn is_nvme(&self) -> bool {
        self.class_code == 0x01 && self.subclass == 0x08 && self.prog_if == 0x02
    }

    /// Returns `true` if this device is a USB 3.x xHCI host controller (0C:03:30).
    #[inline]
    pub const fn is_xhci(&self) -> bool {
        self.class_code == 0x0C && self.subclass == 0x03 && self.prog_if == 0x30
    }

    #[inline]
    pub const fn abar_phys(&self) -> u64 {
        (self.bar5 & 0xFFFF_F000) as u64
    }

    #[inline]
    pub const fn bar0_phys(&self) -> u64 {
        (self.bar0 & 0xFFFF_FFF0) as u64
    }
}

static PCI_DEVICES: Mutex<Vec<PciDevice>> = Mutex::new(Vec::new());

pub fn read_u32(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    let addr: u32 = 0x8000_0000
        | ((bus as u32) << 16)
        | (((dev & 0x1F) as u32) << 11)
        | (((func & 0x07) as u32) << 8)
        | ((offset & 0xFC) as u32);
    unsafe {
        Port::<u32>::new(PCI_CONFIG_ADDR).write(addr);
        Port::<u32>::new(PCI_CONFIG_DATA).read()
    }
}

#[inline]
pub fn read_u16(bus: u8, dev: u8, func: u8, offset: u8) -> u16 {
    let val = read_u32(bus, dev, func, offset & 0xFC);
    ((val >> ((offset & 2) * 8)) & 0xFFFF) as u16
}

#[inline]
pub fn read_u8(bus: u8, dev: u8, func: u8, offset: u8) -> u8 {
    let val = read_u32(bus, dev, func, offset & 0xFC);
    ((val >> ((offset & 3) * 8)) & 0xFF) as u8
}

/// Write a 32-bit aligned dword to PCI configuration space (`0xCF8`/`0xCFC`).
pub fn write_u32(bus: u8, dev: u8, func: u8, offset: u8, value: u32) {
    let addr: u32 = 0x8000_0000
        | ((bus as u32) << 16)
        | (((dev & 0x1F) as u32) << 11)
        | (((func & 0x07) as u32) << 8)
        | ((offset & 0xFC) as u32);
    unsafe {
        Port::<u32>::new(PCI_CONFIG_ADDR).write(addr);
        Port::<u32>::new(PCI_CONFIG_DATA).write(value);
    }
}

/// Enable Memory Space Access (bit 1) and PCI Bus Master DMA (bit 2).
pub fn enable_bus_mastering(dev: &PciDevice) {
    let cmd_status = read_u32(dev.bus, dev.device, dev.function, 0x04);
    let updated = (cmd_status & 0x0000_FFFF) | (1 << 1) | (1 << 2);
    write_u32(dev.bus, dev.device, dev.function, 0x04, updated);
}

/// Read a 32-bit or 64-bit PCI Memory BAR (`bar_idx` in `0..=5`) and return its physical base.
pub fn read_bar_mmio_64(dev: &PciDevice, bar_idx: u8) -> u64 {
    if bar_idx > 5 {
        return 0;
    }
    let off = 0x10 + bar_idx * 4;
    let lo = read_u32(dev.bus, dev.device, dev.function, off);
    if (lo & 1) != 0 {
        return 0; // I/O space BAR, not MMIO
    }
    let base_lo = (lo & 0xFFFF_FFF0) as u64;
    if (lo & 0x06) == 0x04 && bar_idx < 5 {
        let hi = read_u32(dev.bus, dev.device, dev.function, off + 4) as u64;
        (hi << 32) | base_lo
    } else {
        base_lo
    }
}

pub const fn vendor_name(vendor_id: u16) -> &'static str {
    match vendor_id {
        0x8086 => "Intel",
        0x106B => "Apple",
        0x1234 => "QEMU/Bochs",
        0x1B36 => "RedHat/QEMU",
        0x1AF4 => "VirtIO",
        0x1002 => "AMD/ATI",
        0x1022 => "AMD",
        0x10DE => "NVIDIA",
        0x14E4 => "Broadcom",
        0x144D => "Samsung",
        0x10EC => "Realtek",
        _ => "Unknown",
    }
}

pub const fn class_name(class: u8, subclass: u8, prog_if: u8) -> &'static str {
    match (class, subclass, prog_if) {
        (0x01, 0x01, _) => "IDE Controller",
        (0x01, 0x06, 0x01) => "SATA AHCI",
        (0x01, 0x06, _) => "SATA Controller",
        (0x01, 0x08, 0x02) => "NVMe Storage",
        (0x01, _, _) => "Mass Storage",
        (0x02, 0x00, _) => "Ethernet NIC",
        (0x02, 0x80, _) => "Wi-Fi / Net",
        (0x02, _, _) => "Network",
        (0x03, 0x00, _) => "VGA Display",
        (0x03, _, _) => "Display Ctrl",
        (0x04, 0x03, _) => "HD Audio",
        (0x04, _, _) => "Multimedia",
        (0x06, 0x00, _) => "Host Bridge",
        (0x06, 0x01, _) => "ISA Bridge",
        (0x06, 0x04, _) => "PCIe Bridge",
        (0x06, 0x80, _) => "Other Bridge",
        (0x06, _, _) => "Bridge",
        (0x08, _, _) => "System Periph",
        (0x0C, 0x03, 0x30) => "USB xHCI",
        (0x0C, 0x03, 0x20) => "USB EHCI",
        (0x0C, 0x03, _) => "USB Controller",
        (0x0C, 0x05, _) => "SMBus Ctrl",
        (0x0C, _, _) => "Serial Bus",
        _ => "PCI Device",
    }
}

fn scan_bus(bus: u8, visited: &mut [bool; 256], out: &mut Vec<PciDevice>) {
    if visited[bus as usize] {
        return;
    }
    visited[bus as usize] = true;

    for dev in 0..32u8 {
        if read_u16(bus, dev, 0, 0x00) == 0xFFFF {
            continue;
        }

        let hdr0 = read_u8(bus, dev, 0, 0x0E);
        let max_func = if (hdr0 & 0x80) != 0 { 8u8 } else { 1u8 };

        for func in 0..max_func {
            let vendor_id = read_u16(bus, dev, func, 0x00);
            if vendor_id == 0xFFFF {
                continue;
            }

            let device_id = read_u16(bus, dev, func, 0x02);
            let class_reg = read_u32(bus, dev, func, 0x08);
            let prog_if = ((class_reg >> 8) & 0xFF) as u8;
            let subclass = ((class_reg >> 16) & 0xFF) as u8;
            let class_code = ((class_reg >> 24) & 0xFF) as u8;
            let header_type = read_u8(bus, dev, func, 0x0E) & 0x7F;
            let irq_line = read_u8(bus, dev, func, 0x3C);

            let (bar0, bar5) = if header_type == 0 {
                (read_u32(bus, dev, func, 0x10), read_u32(bus, dev, func, 0x24))
            } else {
                (0, 0)
            };

            out.push(PciDevice {
                bus,
                device: dev,
                function: func,
                vendor_id,
                device_id,
                class_code,
                subclass,
                prog_if,
                header_type,
                irq_line,
                bar0,
                bar5,
            });

            if class_code == 0x06 && subclass == 0x04 && header_type == 1 {
                let secondary_bus = read_u8(bus, dev, func, 0x19);
                if secondary_bus != 0 {
                    scan_bus(secondary_bus, visited, out);
                }
            }
        }
    }
}

pub fn init() -> usize {
    let mut visited = [false; 256];
    let mut found: Vec<PciDevice> = Vec::with_capacity(16);

    let root_hdr = read_u8(0, 0, 0, 0x0E);
    if (root_hdr & 0x80) == 0 {
        scan_bus(0, &mut visited, &mut found);
    } else {
        for func in 0..8u8 {
            if read_u16(0, 0, func, 0x00) != 0xFFFF {
                scan_bus(func, &mut visited, &mut found);
            }
        }
    }

    let count = found.len();
    crate::serial_println!("[PCI ] Enumerated {} PCI/PCIe device(s):", count);
    for d in &found {
        crate::serial_println!(
            "[PCI ]   {:02X}:{:02X}.{}  {:04X}:{:04X}  [{:<11}] {:<14} (cls {:02X}:{:02X}:{:02X} H={} IRQ={})",
            d.bus,
            d.device,
            d.function,
            d.vendor_id,
            d.device_id,
            vendor_name(d.vendor_id),
            class_name(d.class_code, d.subclass, d.prog_if),
            d.class_code,
            d.subclass,
            d.prog_if,
            d.header_type,
            d.irq_line
        );
    }

    *PCI_DEVICES.lock() = found;

    if let Some(ahci) = find_ahci() {
        crate::serial_println!(
            "[PCI ] AHCI SATA controller detected: {:02X}:{:02X}.{} ({:04X}:{:04X}) ABAR=0x{:08X} IRQ={}",
            ahci.bus,
            ahci.device,
            ahci.function,
            ahci.vendor_id,
            ahci.device_id,
            ahci.abar_phys(),
            ahci.irq_line
        );
    }
    if let Some(nvme) = find_nvme() {
        crate::serial_println!(
            "[PCI ] NVMe storage controller detected: {:02X}:{:02X}.{} ({:04X}:{:04X}) BAR0=0x{:08X} IRQ={}",
            nvme.bus,
            nvme.device,
            nvme.function,
            nvme.vendor_id,
            nvme.device_id,
            nvme.bar0_phys(),
            nvme.irq_line
        );
    }
    if let Some(xhci) = find_xhci() {
        crate::serial_println!(
            "[PCI ] USB xHCI controller detected: {:02X}:{:02X}.{} ({:04X}:{:04X}) BAR0=0x{:012X} IRQ={}",
            xhci.bus,
            xhci.device,
            xhci.function,
            xhci.vendor_id,
            xhci.device_id,
            read_bar_mmio_64(&xhci, 0),
            xhci.irq_line
        );
    }

    count
}

pub fn list() -> Vec<PciDevice> {
    PCI_DEVICES.lock().clone()
}

pub fn find_ahci() -> Option<PciDevice> {
    PCI_DEVICES.lock().iter().copied().find(|d| d.is_ahci())
}

pub fn find_nvme() -> Option<PciDevice> {
    PCI_DEVICES.lock().iter().copied().find(|d| d.is_nvme())
}

/// Find the first USB 3.x xHCI Host Controller (class 0C:03:30).
pub fn find_xhci() -> Option<PciDevice> {
    PCI_DEVICES.lock().iter().copied().find(|d| d.is_xhci())
}
