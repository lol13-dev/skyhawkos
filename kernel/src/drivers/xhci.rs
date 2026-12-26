use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};
use spin::Mutex;

use crate::arch::x86_64::memory::{
    alloc_zeroed_frame, map_page, phys_to_virt, PageFlags, PAGE_SIZE,
};
use crate::drivers::keyboard::{self, KeyEvent};
use crate::drivers::mouse;
use crate::drivers::pci;

/// Dedicated supervisor-only higher-half MMIO window for USB xHCI (up to 64 KiB = 16 pages).
const XHCI_MMIO_VA: u64 = 0xFFFF_9830_0000_0000;
const XHCI_MAX_MMIO_PAGES: usize = 16;

// TRB Ring dimensions (1 x 4 KiB frame = 256 TRBs of 16 bytes each)
const RING_TRBS: usize = 256;
const RING_USABLE: usize = RING_TRBS - 1; // Final slot holds Link TRB on producer rings

// xHCI TRB Types (xHCI 1.2 Table 6-91)
const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_ADDRESS_DEV: u32 = 11;
const TRB_CONFIG_EP: u32 = 12;
const TRB_TRANSFER_EVENT: u32 = 32;
const TRB_CMD_COMPLETION: u32 = 33;

// Completion Codes
const CC_SUCCESS: u8 = 1;
const CC_SHORT_PACKET: u8 = 13;

// xHCI Operational Register offsets (from op_base)
const OP_USBCMD: usize = 0x00;
const OP_USBSTS: usize = 0x04;
const OP_CRCR: usize = 0x18;
const OP_DCBAAP: usize = 0x30;
const OP_CONFIG: usize = 0x38;
const OP_PORTSC_BASE: usize = 0x400;

const USBCMD_RS: u32 = 1 << 0;
const USBCMD_HCRST: u32 = 1 << 1;
const USBSTS_HCH: u32 = 1 << 0;
const USBSTS_CNR: u32 = 1 << 11;

const PORTSC_CCS: u32 = 1 << 0;
const PORTSC_PED: u32 = 1 << 1;
const PORTSC_PR: u32 = 1 << 4;
const PORTSC_PP: u32 = 1 << 9;
const PORTSC_RW1C_MASK: u32 = 0x00FE_0000;

// Runtime Interrupter 0 offsets (from rt_base + 0x20)
const IR0_ERSTSZ: usize = 0x28;
const IR0_ERSTBA: usize = 0x30;
const IR0_ERDP: usize = 0x38;

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct Trb {
    param: u64,
    status: u32,
    control: u32,
}

#[repr(C, align(16))]
struct ErstEntry {
    base: u64,
    size: u32,
    reserved: u32,
}

struct ProducerRing {
    phys: u64,
    enqueue: usize,
    cycle: bool,
}

impl ProducerRing {
    fn new() -> Option<Self> {
        let phys = alloc_zeroed_frame()?;
        Some(Self {
            phys,
            enqueue: 0,
            cycle: true,
        })
    }

    fn push(&mut self, param: u64, status: u32, control_no_cycle: u32) -> u64 {
        let idx = self.enqueue;
        let trb_phys = self.phys + (idx * 16) as u64;
        let cbit = if self.cycle { 1u32 } else { 0u32 };

        // SAFETY: Ring frame is 4 KiB-aligned, mapped in HHDM, and exclusively owned by xHCI lock.
        unsafe {
            let ptr = (phys_to_virt(self.phys) as *mut Trb).add(idx);
            write_volatile(&mut (*ptr).param, param);
            write_volatile(&mut (*ptr).status, status);
            fence(Ordering::SeqCst);
            write_volatile(&mut (*ptr).control, (control_no_cycle & !1u32) | cbit);
        }

        self.enqueue += 1;
        if self.enqueue == RING_USABLE {
            // Write Link TRB at slot 255 pointing back to slot 0 with Toggle Cycle (bit 1)
            let link_ctrl = (TRB_LINK << 10) | (1 << 1) | cbit;
            unsafe {
                let link_ptr = (phys_to_virt(self.phys) as *mut Trb).add(RING_USABLE);
                write_volatile(&mut (*link_ptr).param, self.phys);
                write_volatile(&mut (*link_ptr).status, 0);
                fence(Ordering::SeqCst);
                write_volatile(&mut (*link_ptr).control, link_ctrl);
            }
            self.enqueue = 0;
            self.cycle = !self.cycle;
        }

        trb_phys
    }
}

struct EventRing {
    ring_phys: u64,
    erst_phys: u64,
    dequeue: usize,
    cycle: bool,
}

impl EventRing {
    fn new() -> Option<Self> {
        let ring_phys = alloc_zeroed_frame()?;
        let erst_phys = alloc_zeroed_frame()?;
        unsafe {
            let erst = phys_to_virt(erst_phys) as *mut ErstEntry;
            write_volatile(&mut (*erst).base, ring_phys);
            write_volatile(&mut (*erst).size, RING_TRBS as u32);
            write_volatile(&mut (*erst).reserved, 0);
        }
        Some(Self {
            ring_phys,
            erst_phys,
            dequeue: 0,
            cycle: true,
        })
    }

    fn pop(&mut self, rt_base: usize) -> Option<Trb> {
        let idx = self.dequeue;
        let trb = unsafe {
            let ptr = (phys_to_virt(self.ring_phys) as *const Trb).add(idx);
            let control = read_volatile(&(*ptr).control);
            let trb_cycle = (control & 1) != 0;
            if trb_cycle != self.cycle {
                return None;
            }
            fence(Ordering::SeqCst);
            Trb {
                param: read_volatile(&(*ptr).param),
                status: read_volatile(&(*ptr).status),
                control,
            }
        };

        self.dequeue += 1;
        if self.dequeue == RING_TRBS {
            self.dequeue = 0;
            self.cycle = !self.cycle;
        }

        let new_erdp = (self.ring_phys + (self.dequeue * 16) as u64) | (1 << 3); // Clear EHB
        unsafe {
            write_reg64(rt_base + IR0_ERDP, new_erdp);
        }
        Some(trb)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HidKind {
    Keyboard,
    Mouse,
}

impl HidKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keyboard => "HID Keyboard",
            Self::Mouse => "HID Mouse",
        }
    }
}

#[derive(Clone, Copy)]
pub struct UsbHidSnapshot {
    pub port: u8,
    pub slot_id: u8,
    pub speed: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub kind: HidKind,
    pub ep_dci: u8,
    pub max_packet: u16,
    pub reports: u64,
}

#[derive(Clone)]
pub struct XhciStatus {
    pub version: u16,
    pub bar0_phys: u64,
    pub ctx_size: usize,
    pub max_slots: u8,
    pub max_ports: u8,
    pub devices: Vec<UsbHidSnapshot>,
}

struct HidDevice {
    port: u8,
    slot_id: u8,
    speed: u8,
    vendor_id: u16,
    product_id: u16,
    kind: HidKind,
    ep_dci: u8,
    max_packet: u16,
    intr_ring: ProducerRing,
    report_buf_phys: u64,
    prev_keys: [u8; 6],
    caps_lock: bool,
    reports: u64,
}

struct XhciController {
    bar0_phys: u64,
    version: u16,
    op_base: usize,
    rt_base: usize,
    db_base: usize,
    ctx_size: usize,
    max_slots: u8,
    max_ports: u8,
    dcbaa_phys: u64,
    cmd_ring: ProducerRing,
    evt_ring: EventRing,
    ctrl_buf_phys: u64,
    hid_devices: Vec<HidDevice>,
}

static XHCI: Mutex<Option<XhciController>> = Mutex::new(None);

#[inline]
unsafe fn read_reg32(addr: usize) -> u32 {
    read_volatile(addr as *const u32)
}

#[inline]
unsafe fn write_reg32(addr: usize, val: u32) {
    write_volatile(addr as *mut u32, val);
}

#[inline]
unsafe fn write_reg64(addr: usize, val: u64) {
    // Split into two 32-bit MMIO writes (safe on all xHCI controllers per spec §5.5.2.3)
    write_volatile(addr as *mut u32, (val & 0xFFFF_FFFF) as u32);
    write_volatile((addr + 4) as *mut u32, (val >> 32) as u32);
}

impl XhciController {
    #[inline]
    fn ring_doorbell(&self, slot: u8, target: u32) {
        fence(Ordering::SeqCst);
        unsafe {
            write_reg32(self.db_base + (slot as usize) * 4, target);
        }
    }

    fn send_command(
        &mut self,
        param: u64,
        status: u32,
        control: u32,
    ) -> Result<(u8, u8), &'static str> {
        let cmd_phys = self.cmd_ring.push(param, status, control);
        self.ring_doorbell(0, 0);

        for _ in 0..3_000_000 {
            if let Some(ev) = self.evt_ring.pop(self.rt_base) {
                let ev_type = (ev.control >> 10) & 0x3F;
                if ev_type == TRB_CMD_COMPLETION && ev.param == cmd_phys {
                    let cc = ((ev.status >> 24) & 0xFF) as u8;
                    let slot = ((ev.control >> 24) & 0xFF) as u8;
                    if cc == CC_SUCCESS {
                        return Ok((slot, cc));
                    }
                    return Err("xHCI command failed");
                }
            }
            core::hint::spin_loop();
        }
        Err("xHCI command timeout")
    }

    fn control_transfer(
        &mut self,
        slot_id: u8,
        ep0_ring: &mut ProducerRing,
        bm_request_type: u8,
        b_request: u8,
        w_value: u16,
        w_index: u16,
        w_length: u16,
        dir_in: bool,
    ) -> Result<usize, &'static str> {
        let setup_pkt: u64 = (bm_request_type as u64)
            | ((b_request as u64) << 8)
            | ((w_value as u64) << 16)
            | ((w_index as u64) << 32)
            | ((w_length as u64) << 48);

        let trt: u32 = if w_length == 0 {
            0
        } else if dir_in {
            3 // IN Data Stage
        } else {
            2 // OUT Data Stage
        };

        // 1. Setup Stage TRB (IDT=1)
        ep0_ring.push(setup_pkt, 8, (TRB_SETUP << 10) | (1 << 6) | (trt << 16));

        // 2. Data Stage TRB (if wLength > 0)
        if w_length > 0 {
            let dir_bit = if dir_in { 1u32 << 16 } else { 0u32 };
            ep0_ring.push(
                self.ctrl_buf_phys,
                w_length as u32,
                (TRB_DATA << 10) | dir_bit,
            );
        }

        // 3. Status Stage TRB (IOC=1; DIR=IN when no-data or OUT, DIR=OUT when IN)
        let status_dir = if w_length == 0 || !dir_in {
            1u32 << 16
        } else {
            0u32
        };
        let status_phys = ep0_ring.push(0, 0, (TRB_STATUS << 10) | (1 << 5) | status_dir);

        // Ring Doorbell for slot_id, EP0 (DCI = 1)
        self.ring_doorbell(slot_id, 1);

        for _ in 0..3_000_000 {
            if let Some(ev) = self.evt_ring.pop(self.rt_base) {
                let ev_type = (ev.control >> 10) & 0x3F;
                if ev_type == TRB_TRANSFER_EVENT && ev.param == status_phys {
                    let cc = ((ev.status >> 24) & 0xFF) as u8;
                    if cc == CC_SUCCESS || cc == CC_SHORT_PACKET {
                        return Ok(w_length as usize);
                    }
                    return Err("USB control transfer failed");
                }
            }
            core::hint::spin_loop();
        }
        Err("USB control transfer timeout")
    }

    fn queue_hid_in(&mut self, dev_idx: usize) {
        let (slot_id, dci, buf_phys, max_pkt) = {
            let d = &mut self.hid_devices[dev_idx];
            // Normal TRB: IOC=1 (bit 5) | ISP=1 (bit 2)
            let len = (d.max_packet as u32).min(64).max(8);
            d.intr_ring.push(
                d.report_buf_phys,
                len,
                (TRB_NORMAL << 10) | (1 << 5) | (1 << 2),
            );
            (d.slot_id, d.ep_dci, d.report_buf_phys, len)
        };
        let _ = (buf_phys, max_pkt);
        self.ring_doorbell(slot_id, dci as u32);
    }

    fn probe_port(&mut self, port_idx: u8) {
        let portsc_addr = self.op_base + OP_PORTSC_BASE + (port_idx as usize) * 0x10;
        let portsc = unsafe { read_reg32(portsc_addr) };
        if (portsc & PORTSC_CCS) == 0 {
            return;
        }

        // Reset USB2 port if connected but not yet enabled
        if (portsc & PORTSC_PED) == 0 {
            unsafe {
                let reset_val = (portsc & PORTSC_PP) | PORTSC_PR;
                write_reg32(portsc_addr, reset_val);
            }
            let mut ready = false;
            for _ in 0..2_000_000 {
                let cur = unsafe { read_reg32(portsc_addr) };
                if (cur & PORTSC_PR) == 0 && (cur & PORTSC_PED) != 0 {
                    // Clear RW1C change flags (CSC/PRC/etc.) without clearing PED
                    unsafe {
                        write_reg32(portsc_addr, (cur & PORTSC_PP) | PORTSC_RW1C_MASK);
                    }
                    ready = true;
                    break;
                }
                core::hint::spin_loop();
            }
            if !ready {
                return;
            }
        }

        let portsc = unsafe { read_reg32(portsc_addr) };
        let speed = ((portsc >> 10) & 0x0F) as u8;
        let port_id_1based = port_idx + 1;

        // 1. Enable Slot
        let Ok((slot_id, _)) = self.send_command(0, 0, TRB_ENABLE_SLOT << 10) else {
            return;
        };
        if slot_id == 0 || slot_id > self.max_slots {
            return;
        }

        // 2. Allocate Output Device Context, Input Context, and EP0 Transfer Ring
        let Some(out_ctx_phys) = alloc_zeroed_frame() else {
            return;
        };
        let Some(in_ctx_phys) = alloc_zeroed_frame() else {
            return;
        };
        let Some(mut ep0_ring) = ProducerRing::new() else {
            return;
        };

        // Install Output Device Context in DCBAA[slot_id]
        unsafe {
            let dcbaa = phys_to_virt(self.dcbaa_phys) as *mut u64;
            write_volatile(dcbaa.add(slot_id as usize), out_ctx_phys);
        }

        // Initial EP0 Max Packet Size from port speed (LS/FS=8, HS=64, SS=512)
        let ep0_mps: u32 = match speed {
            1 | 2 => 8,
            3 => 64,
            _ => 512,
        };

        // Build Input Context for Address Device: A0 (Slot) | A1 (EP0)
        unsafe {
            let in_base = phys_to_virt(in_ctx_phys);
            let icc = in_base as *mut u32;
            write_volatile(icc.add(1), 0x03); // Add Slot (bit 0) + EP0 (bit 1)

            let slot_ctx = in_base.add(self.ctx_size) as *mut u32;
            write_volatile(slot_ctx.add(0), ((speed as u32) << 20) | (1u32 << 27));
            write_volatile(slot_ctx.add(1), (port_id_1based as u32) << 16);

            let ep0_ctx = in_base.add(self.ctx_size * 2) as *mut u32;
            write_volatile(ep0_ctx.add(1), (3u32 << 1) | (4u32 << 3) | (ep0_mps << 16));
            let tr_deq = ep0_ring.phys | 1; // DCS = 1
            write_volatile(ep0_ctx.add(2), (tr_deq & 0xFFFF_FFFF) as u32);
            write_volatile(ep0_ctx.add(3), (tr_deq >> 32) as u32);
            write_volatile(ep0_ctx.add(4), 8); // Average TRB length
        }

        // 3. Issue Address Device command
        let addr_ctrl = (TRB_ADDRESS_DEV << 10) | ((slot_id as u32) << 24);
        if self.send_command(in_ctx_phys, 0, addr_ctrl).is_err() {
            return;
        }

        // 4. GET_DESCRIPTOR (Device, 18 bytes)
        unsafe {
            core::ptr::write_bytes(phys_to_virt(self.ctrl_buf_phys), 0, 64);
        }
        if self
            .control_transfer(slot_id, &mut ep0_ring, 0x80, 0x06, 0x0100, 0, 18, true)
            .is_err()
        {
            return;
        }
        let (vid, pid) = unsafe {
            let b = core::slice::from_raw_parts(phys_to_virt(self.ctrl_buf_phys), 18);
            (
                u16::from_le_bytes([b[8], b[9]]),
                u16::from_le_bytes([b[10], b[11]]),
            )
        };

        // 5. GET_DESCRIPTOR (Configuration header 9B -> full config up to 256B)
        unsafe {
            core::ptr::write_bytes(phys_to_virt(self.ctrl_buf_phys), 0, 256);
        }
        if self
            .control_transfer(slot_id, &mut ep0_ring, 0x80, 0x06, 0x0200, 0, 9, true)
            .is_err()
        {
            return;
        }
        let total_len = unsafe {
            let b = core::slice::from_raw_parts(phys_to_virt(self.ctrl_buf_phys), 9);
            u16::from_le_bytes([b[2], b[3]]).min(256)
        };
        if total_len < 9 {
            return;
        }
        if self
            .control_transfer(
                slot_id,
                &mut ep0_ring,
                0x80,
                0x06,
                0x0200,
                0,
                total_len,
                true,
            )
            .is_err()
        {
            return;
        }

        // 6. Parse Configuration descriptor for HID Boot Keyboard (3/1/1) or Boot Mouse (3/1/2)
        let cfg = unsafe {
            core::slice::from_raw_parts(phys_to_virt(self.ctrl_buf_phys), total_len as usize)
        };
        let config_val = cfg[5].max(1);

        let mut hid_kind: Option<HidKind> = None;
        let mut hid_iface: u8 = 0;
        let mut in_hid_iface = false;
        let mut ep_info: Option<(u8, u16, u8)> = None; // (ep_num, max_packet, bInterval)

        let mut off = 0usize;
        while off + 2 <= cfg.len() {
            let dlen = cfg[off] as usize;
            let dtype = cfg[off + 1];
            if dlen < 2 || off + dlen > cfg.len() {
                break;
            }
            if dtype == 4 && dlen >= 9 {
                // Interface Descriptor
                let iface_num = cfg[off + 2];
                let cls = cfg[off + 5];
                let sub = cfg[off + 6];
                let proto = cfg[off + 7];
                if cls == 3 && sub == 1 && (proto == 1 || proto == 2) {
                    hid_kind = Some(if proto == 1 {
                        HidKind::Keyboard
                    } else {
                        HidKind::Mouse
                    });
                    hid_iface = iface_num;
                    in_hid_iface = true;
                } else {
                    in_hid_iface = false;
                }
            } else if dtype == 5 && dlen >= 7 && in_hid_iface && ep_info.is_none() {
                // Endpoint Descriptor: Interrupt (attr & 3 == 3) + IN (addr & 0x80 != 0)
                let ep_addr = cfg[off + 2];
                let bm_attr = cfg[off + 3];
                if (ep_addr & 0x80) != 0 && (bm_attr & 0x03) == 3 {
                    let ep_num = ep_addr & 0x0F;
                    let mps = u16::from_le_bytes([cfg[off + 4], cfg[off + 5]]) & 0x07FF;
                    let interval = cfg[off + 6];
                    ep_info = Some((ep_num, mps.max(8), interval));
                }
            }
            off += dlen;
        }

        let (Some(kind), Some((ep_num, max_packet, b_interval))) = (hid_kind, ep_info) else {
            crate::serial_println!(
                "[XHCI] Port {} slot {} ({:04X}:{:04X}) enumerated (non-HID boot device)",
                port_id_1based,
                slot_id,
                vid,
                pid
            );
            return;
        };

        // 7. SET_CONFIGURATION, SET_PROTOCOL(Boot=0), SET_IDLE(0)
        if self
            .control_transfer(
                slot_id,
                &mut ep0_ring,
                0x00,
                0x09,
                config_val as u16,
                0,
                0,
                false,
            )
            .is_err()
        {
            return;
        }
        let _ = self.control_transfer(
            slot_id,
            &mut ep0_ring,
            0x21,
            0x0B,
            0, // Boot Protocol
            hid_iface as u16,
            0,
            false,
        );
        let _ = self.control_transfer(
            slot_id,
            &mut ep0_ring,
            0x21,
            0x0A,
            0, // Indefinite idle (report on change)
            hid_iface as u16,
            0,
            false,
        );

        // 8. Configure Interrupt IN Endpoint (DCI = ep_num * 2 + 1)
        let dci = ep_num * 2 + 1;
        let Some(intr_ring) = ProducerRing::new() else {
            return;
        };
        let Some(report_buf_phys) = alloc_zeroed_frame() else {
            return;
        };

        let xhci_interval: u32 = if speed == 1 || speed == 2 {
            // Full/Low Speed: bInterval is in ms; convert to exponent of 125us microframes (3..=10)
            let uf = (b_interval.max(1) as u32) * 8;
            let mut exp = 3u32;
            while exp < 10 && (1u32 << (exp + 1)) <= uf {
                exp += 1;
            }
            exp
        } else {
            (b_interval.saturating_sub(1) as u32).min(15)
        };

        unsafe {
            let in_base = phys_to_virt(in_ctx_phys);
            core::ptr::write_bytes(in_base, 0, PAGE_SIZE);

            let icc = in_base as *mut u32;
            write_volatile(icc.add(1), (1u32 << 0) | (1u32 << (dci as u32)));

            // Copy Slot Context from Output Device Context and update Context Entries >= dci
            let out_slot = phys_to_virt(out_ctx_phys) as *const u32;
            let in_slot = in_base.add(self.ctx_size) as *mut u32;
            let mut dw0 = read_volatile(out_slot.add(0));
            let old_entries = (dw0 >> 27) & 0x1F;
            let new_entries = old_entries.max(dci as u32);
            dw0 = (dw0 & !(0x1F << 27)) | (new_entries << 27);
            write_volatile(in_slot.add(0), dw0);
            write_volatile(in_slot.add(1), read_volatile(out_slot.add(1)));

            // Interrupt IN Endpoint Context at Input Context index (1 + dci)
            let ep_ctx = in_base.add(self.ctx_size * (1 + dci as usize)) as *mut u32;
            write_volatile(ep_ctx.add(0), xhci_interval << 16);
            write_volatile(
                ep_ctx.add(1),
                (3u32 << 1) | (7u32 << 3) | ((max_packet as u32) << 16),
            );
            let tr_deq = intr_ring.phys | 1; // DCS = 1
            write_volatile(ep_ctx.add(2), (tr_deq & 0xFFFF_FFFF) as u32);
            write_volatile(ep_ctx.add(3), (tr_deq >> 32) as u32);
            write_volatile(
                ep_ctx.add(4),
                (max_packet as u32) | ((max_packet as u32) << 16),
            );
        }

        let cfg_ctrl = (TRB_CONFIG_EP << 10) | ((slot_id as u32) << 24);
        if self.send_command(in_ctx_phys, 0, cfg_ctrl).is_err() {
            return;
        }

        let dev_idx = self.hid_devices.len();
        self.hid_devices.push(HidDevice {
            port: port_id_1based,
            slot_id,
            speed,
            vendor_id: vid,
            product_id: pid,
            kind,
            ep_dci: dci,
            max_packet,
            intr_ring,
            report_buf_phys,
            prev_keys: [0; 6],
            caps_lock: false,
            reports: 0,
        });

        // 9. Arm first Interrupt IN transfer for live HID reports
        self.queue_hid_in(dev_idx);

        crate::serial_println!(
            "[XHCI]   Port {} slot {}: {} ({:04X}:{:04X}, speed={}, EP DCI={}, MPS={}B)",
            port_id_1based,
            slot_id,
            kind.as_str(),
            vid,
            pid,
            speed,
            dci,
            max_packet
        );
    }

    fn process_events(&mut self) {
        let mut to_rearm: Vec<usize> = Vec::new();

        for _ in 0..32 {
            let Some(ev) = self.evt_ring.pop(self.rt_base) else {
                break;
            };
            let ev_type = (ev.control >> 10) & 0x3F;
            if ev_type != TRB_TRANSFER_EVENT {
                continue;
            }
            let slot_id = ((ev.control >> 24) & 0xFF) as u8;
            let ep_dci = ((ev.control >> 16) & 0x1F) as u8;
            let cc = ((ev.status >> 24) & 0xFF) as u8;

            if let Some(idx) = self
                .hid_devices
                .iter()
                .position(|d| d.slot_id == slot_id && d.ep_dci == ep_dci)
            {
                if cc == CC_SUCCESS || cc == CC_SHORT_PACKET {
                    let dev = &mut self.hid_devices[idx];
                    dev.reports = dev.reports.saturating_add(1);
                    let mut report = [0u8; 8];
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            phys_to_virt(dev.report_buf_phys),
                            report.as_mut_ptr(),
                            8,
                        );
                    }
                    match dev.kind {
                        HidKind::Keyboard => handle_boot_keyboard(dev, &report),
                        HidKind::Mouse => handle_boot_mouse(&report),
                    }
                }
                to_rearm.push(idx);
            }
        }

        for idx in to_rearm {
            self.queue_hid_in(idx);
        }
    }
}

fn handle_boot_mouse(report: &[u8; 8]) {
    let buttons = report[0] & 0x07;
    let dx = report[1] as i8 as i32;
    let dy = report[2] as i8 as i32; // USB HID Boot Mouse: +Y is downward
    mouse::push_usb_report(dx, dy, buttons);
}

fn handle_boot_keyboard(dev: &mut HidDevice, report: &[u8; 8]) {
    let mods = report[0];
    let shift = (mods & 0x22) != 0; // LShift (bit 1) | RShift (bit 5)
    let ctrl_or_alt = (mods & 0x55) != 0; // LCtrl/LAlt/RCtrl/RAlt

    let cur_keys = &report[2..8];
    for &code in cur_keys {
        if code == 0 || code == 1 {
            continue;
        }
        if dev.prev_keys.contains(&code) {
            continue; // Still held from previous report
        }
        if code == 0x39 {
            dev.caps_lock = !dev.caps_lock;
            continue;
        }
        if ctrl_or_alt {
            continue; // Ignore Ctrl/Alt chords (e.g. QEMU Ctrl+Alt+G)
        }
        if let Some(ev) = decode_hid_usage(code, shift, dev.caps_lock) {
            keyboard::push_usb_event(ev);
        }
    }
    dev.prev_keys.copy_from_slice(cur_keys);
}

fn decode_hid_usage(usage: u8, shift: bool, caps: bool) -> Option<KeyEvent> {
    let upper = shift ^ caps;
    match usage {
        0x04..=0x1D => {
            let base = if upper { b'A' } else { b'a' };
            Some(KeyEvent::Char((base + (usage - 0x04)) as char))
        }
        0x1E => Some(KeyEvent::Char(if shift { '!' } else { '1' })),
        0x1F => Some(KeyEvent::Char(if shift { '@' } else { '2' })),
        0x20 => Some(KeyEvent::Char(if shift { '#' } else { '3' })),
        0x21 => Some(KeyEvent::Char(if shift { '$' } else { '4' })),
        0x22 => Some(KeyEvent::Char(if shift { '%' } else { '5' })),
        0x23 => Some(KeyEvent::Char(if shift { '^' } else { '6' })),
        0x24 => Some(KeyEvent::Char(if shift { '&' } else { '7' })),
        0x25 => Some(KeyEvent::Char(if shift { '*' } else { '8' })),
        0x26 => Some(KeyEvent::Char(if shift { '(' } else { '9' })),
        0x27 => Some(KeyEvent::Char(if shift { ')' } else { '0' })),
        0x28 => Some(KeyEvent::Enter),
        0x29 => Some(KeyEvent::Escape),
        0x2A => Some(KeyEvent::Backspace),
        0x2B => Some(KeyEvent::Tab),
        0x2C => Some(KeyEvent::Char(' ')),
        0x2D => Some(KeyEvent::Char(if shift { '_' } else { '-' })),
        0x2E => Some(KeyEvent::Char(if shift { '+' } else { '=' })),
        0x2F => Some(KeyEvent::Char(if shift { '{' } else { '[' })),
        0x30 => Some(KeyEvent::Char(if shift { '}' } else { ']' })),
        0x31 | 0x32 => Some(KeyEvent::Char(if shift { '|' } else { '\\' })),
        0x33 => Some(KeyEvent::Char(if shift { ':' } else { ';' })),
        0x34 => Some(KeyEvent::Char(if shift { '"' } else { '\'' })),
        0x35 => Some(KeyEvent::Char(if shift { '~' } else { '`' })),
        0x36 => Some(KeyEvent::Char(if shift { '<' } else { ',' })),
        0x37 => Some(KeyEvent::Char(if shift { '>' } else { '.' })),
        0x38 => Some(KeyEvent::Char(if shift { '?' } else { '/' })),
        _ => None,
    }
}

/// Request xHCI ownership from UEFI/BIOS firmware via Extended Capabilities (Cap ID = 1).
unsafe fn perform_bios_handoff(mmio_base: usize, xecp_bytes: usize, mapped_bytes: usize) {
    if xecp_bytes == 0 || xecp_bytes + 4 > mapped_bytes {
        return;
    }
    let mut off = xecp_bytes;
    for _ in 0..32 {
        if off + 4 > mapped_bytes {
            break;
        }
        let reg = read_reg32(mmio_base + off);
        let cap_id = (reg & 0xFF) as u8;
        let next = (((reg >> 8) & 0xFF) as usize) * 4;

        if cap_id == 1 {
            // USB Legacy Support Capability: request OS ownership (bit 24)
            write_reg32(mmio_base + off, reg | (1 << 24));
            for _ in 0..500_000 {
                if (read_reg32(mmio_base + off) & (1 << 16)) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            return;
        }
        if next == 0 {
            break;
        }
        off += next;
    }
}

/// Probe PCI for an xHCI controller, map MMIO uncacheable, reset & start the controller,
/// and enumerate attached USB HID Boot Keyboard & Mouse devices.
pub fn init() -> Option<XhciStatus> {
    let dev = pci::find_xhci()?;
    let bar0_phys = pci::read_bar_mmio_64(&dev, 0);
    if bar0_phys == 0 {
        crate::serial_println!("[XHCI] Controller has empty BAR0; skipping.");
        return None;
    }

    pci::enable_bus_mastering(&dev);

    let mmio_flags = PageFlags::PRESENT
        | PageFlags::WRITABLE
        | PageFlags::WRITE_THROUGH
        | PageFlags::NO_CACHE
        | PageFlags::NO_EXECUTE;

    // Map initial 4 pages (16 KiB) to read capability headers safely
    let mut mapped_pages = 4usize;
    for i in 0..mapped_pages {
        let va = XHCI_MMIO_VA + (i * PAGE_SIZE) as u64;
        let pa = (bar0_phys & !0xFFF) + (i * PAGE_SIZE) as u64;
        if map_page(va, pa, mmio_flags).is_err() {
            crate::serial_println!("[XHCI] Failed to map MMIO page {}.", i);
            return None;
        }
    }

    let mmio_base = XHCI_MMIO_VA as usize;
    let (cap_len, version, hcsparams1, hcsparams2, hccparams1, dboff, rtsoff) = unsafe {
        let cap0 = read_reg32(mmio_base);
        (
            (cap0 & 0xFF) as usize,
            ((cap0 >> 16) & 0xFFFF) as u16,
            read_reg32(mmio_base + 0x04),
            read_reg32(mmio_base + 0x08),
            read_reg32(mmio_base + 0x10),
            (read_reg32(mmio_base + 0x14) & !0x3) as usize,
            (read_reg32(mmio_base + 0x18) & !0x1F) as usize,
        )
    };

    let xecp_bytes = (((hccparams1 >> 16) & 0xFFFF) as usize) * 4;
    let needed_bytes = (cap_len + 0x800)
        .max(dboff + 0x400)
        .max(rtsoff + 0x400)
        .max(if xecp_bytes > 0 {
            xecp_bytes + 0x100
        } else {
            0
        });
    let needed_pages = ((needed_bytes + PAGE_SIZE - 1) / PAGE_SIZE).min(XHCI_MAX_MMIO_PAGES);

    while mapped_pages < needed_pages {
        let va = XHCI_MMIO_VA + (mapped_pages * PAGE_SIZE) as u64;
        let pa = (bar0_phys & !0xFFF) + (mapped_pages * PAGE_SIZE) as u64;
        if map_page(va, pa, mmio_flags).is_err() {
            break;
        }
        mapped_pages += 1;
    }

    let max_slots = ((hcsparams1 & 0xFF) as u8).min(32);
    let max_ports = ((hcsparams1 >> 24) & 0xFF) as u8;
    let ctx_size = if (hccparams1 & (1 << 2)) != 0 { 64 } else { 32 };
    let max_scratchpads =
        ((((hcsparams2 >> 21) & 0x1F) << 5) | ((hcsparams2 >> 27) & 0x1F)) as usize;

    let op_base = mmio_base + cap_len;
    let rt_base = mmio_base + rtsoff;
    let db_base = mmio_base + dboff;

    unsafe {
        // 1. Take ownership from UEFI/BIOS firmware (required on bare-metal Intel/MacBook)
        perform_bios_handoff(mmio_base, xecp_bytes, mapped_pages * PAGE_SIZE);

        // 2. Halt xHC if running, then issue Host Controller Reset (HCRST)
        let cmd = read_reg32(op_base + OP_USBCMD);
        write_reg32(op_base + OP_USBCMD, cmd & !USBCMD_RS);
        for _ in 0..1_000_000 {
            if (read_reg32(op_base + OP_USBSTS) & USBSTS_HCH) != 0 {
                break;
            }
            core::hint::spin_loop();
        }

        write_reg32(op_base + OP_USBCMD, USBCMD_HCRST);
        for _ in 0..2_000_000 {
            let c = read_reg32(op_base + OP_USBCMD);
            let s = read_reg32(op_base + OP_USBSTS);
            if (c & USBCMD_HCRST) == 0 && (s & USBSTS_CNR) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        if (read_reg32(op_base + OP_USBSTS) & USBSTS_CNR) != 0 {
            crate::serial_println!("[XHCI] Controller Not Ready after HCRST.");
            return None;
        }
    }

    // 3. Allocate DCBAA, Scratchpad buffers (if requested), Command Ring, Event Ring, & DMA buffer
    let dcbaa_phys = alloc_zeroed_frame()?;
    if max_scratchpads > 0 && max_scratchpads <= 512 {
        if let Some(sp_arr_phys) = alloc_zeroed_frame() {
            let sp_arr = phys_to_virt(sp_arr_phys) as *mut u64;
            let mut ok = true;
            for i in 0..max_scratchpads {
                if let Some(f) = alloc_zeroed_frame() {
                    unsafe {
                        write_volatile(sp_arr.add(i), f);
                    }
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                unsafe {
                    write_volatile(phys_to_virt(dcbaa_phys) as *mut u64, sp_arr_phys);
                }
            }
        }
    }

    let cmd_ring = ProducerRing::new()?;
    let evt_ring = EventRing::new()?;
    let ctrl_buf_phys = alloc_zeroed_frame()?;

    // 4. Program CONFIG, DCBAAP, CRCR, Event Ring (ERSTSZ -> ERDP -> ERSTBA), and start xHC
    unsafe {
        write_reg32(op_base + OP_CONFIG, max_slots as u32);
        write_reg64(op_base + OP_DCBAAP, dcbaa_phys);
        write_reg64(op_base + OP_CRCR, cmd_ring.phys | 1); // RCS = 1

        write_reg32(rt_base + IR0_ERSTSZ, 1);
        write_reg64(rt_base + IR0_ERDP, evt_ring.ring_phys);
        write_reg64(rt_base + IR0_ERSTBA, evt_ring.erst_phys);

        write_reg32(op_base + OP_USBCMD, USBCMD_RS);
        for _ in 0..1_000_000 {
            if (read_reg32(op_base + OP_USBSTS) & USBSTS_HCH) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }

    crate::serial_println!(
        "[XHCI] Online: xHCI v{:x}.{:02x} BAR0=0x{:012X} -> 0x{:016X} | slots={} ports={} ctx={}B scratchpads={}",
        version >> 8,
        version & 0xFF,
        bar0_phys,
        XHCI_MMIO_VA,
        max_slots,
        max_ports,
        ctx_size,
        max_scratchpads
    );

    let mut ctrl = XhciController {
        bar0_phys,
        version,
        op_base,
        rt_base,
        db_base,
        ctx_size,
        max_slots,
        max_ports,
        dcbaa_phys,
        cmd_ring,
        evt_ring,
        ctrl_buf_phys,
        hid_devices: Vec::new(),
    };

    // 5. Enumerate all connected root hub ports for USB HID Keyboard/Mouse
    for p in 0..max_ports {
        ctrl.probe_port(p);
    }

    let st = build_status(&ctrl);
    *XHCI.lock() = Some(ctrl);
    Some(st)
}

fn build_status(c: &XhciController) -> XhciStatus {
    let devices = c
        .hid_devices
        .iter()
        .map(|d| UsbHidSnapshot {
            port: d.port,
            slot_id: d.slot_id,
            speed: d.speed,
            vendor_id: d.vendor_id,
            product_id: d.product_id,
            kind: d.kind,
            ep_dci: d.ep_dci,
            max_packet: d.max_packet,
            reports: d.reports,
        })
        .collect();
    XhciStatus {
        version: c.version,
        bar0_phys: c.bar0_phys,
        ctx_size: c.ctx_size,
        max_slots: c.max_slots,
        max_ports: c.max_ports,
        devices,
    }
}

/// Non-blocking poll of the xHCI Event Ring (safe to call from main loop and `keyboard::poll_event`).
pub fn poll() {
    if let Some(mut guard) = XHCI.try_lock() {
        if let Some(ctrl) = guard.as_mut() {
            ctrl.process_events();
        }
    }
}

pub fn status() -> Option<XhciStatus> {
    XHCI.lock().as_ref().map(build_status)
}
