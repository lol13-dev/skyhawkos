use x86_64::instructions::port::Port;

// Standard Apple System Management Controller (SMC) LPC I/O ports
const SMC_DATA_PORT: u16 = 0x300;
const SMC_CMD_PORT: u16 = 0x304;
const SMC_ERROR_PORT: u16 = 0x31E;

// SMC protocol command opcodes
const SMC_CMD_READ_BYTES: u8 = 0x10;
const SMC_CMD_WRITE_BYTES: u8 = 0x11;
const SMC_CMD_GET_KEY_INFO: u8 = 0x13;

// SMC status register flags (read from SMC_CMD_PORT)
const SMC_STATUS_DATA_READY: u8 = 0x01;
const SMC_STATUS_BUSY: u8 = 0x02;
const SMC_STATUS_AWAIT_DATA: u8 = 0x04;

// Bounded spin limits so non-Apple hardware or QEMU can never hang
const SMC_WAIT_SPINS: usize = 8_000;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SmcTelemetry {
    pub present: bool,
    pub key_count: u32,
    pub pstr_mw: u32,         // PSTR: Total system power draw (mW)
    pub pcpc_mw: u32,         // PCPC: CPU package power (mW)
    pub pcpg_mw: u32,         // PCPG: GPU power (mW)
    pub batt_full_mah: u16,   // B0FC: Battery full-charge capacity (mAh)
    pub batt_rem_mah: u16,    // B0RM: Battery remaining capacity (mAh)
    pub batt_voltage_mv: u16, // B0AV: Battery pack voltage (mV)
    pub fan0_actual_rpm: u16, // F0Ac: Left fan actual RPM
    pub fan0_target_rpm: u16, // F0Tg: Left fan target RPM
}

impl SmcTelemetry {
    /// Estimate remaining battery capacity in milliwatt-hours (mWh).
    pub fn remaining_mwh(&self) -> Option<u32> {
        if !self.present || self.batt_rem_mah == 0 {
            return None;
        }
        let mv = if self.batt_voltage_mv > 0 {
            self.batt_voltage_mv as u32
        } else {
            11_400 // Nominal 3-cell MacBook Pro A1707 pack voltage (11.4 V)
        };
        Some(((self.batt_rem_mah as u32) * mv) / 1_000)
    }
}

#[derive(Clone, Copy)]
struct KeyInfo {
    data_size: u8,
    data_type: [u8; 4],
}

#[inline]
fn io_delay() {
    // Small port 0x80 POST delay (~1 us) between LPC SMC transactions.
    // SAFETY: Port 0x80 is the architectural diagnostic delay port.
    unsafe {
        let mut post = Port::<u8>::new(0x80);
        post.write(0);
    }
}

#[inline]
fn read_status() -> u8 {
    // SAFETY: Reading LPC SMC status port 0x304 in ring 0.
    unsafe { Port::<u8>::new(SMC_CMD_PORT).read() }
}

fn wait_for_status(mask: u8, expected: u8) -> bool {
    for _ in 0..SMC_WAIT_SPINS {
        let st = read_status();
        if st == 0xFF {
            return false;
        }
        if (st & mask) == expected {
            return true;
        }
        io_delay();
    }
    false
}

fn send_command(cmd: u8) -> bool {
    if !wait_for_status(SMC_STATUS_BUSY, 0) {
        return false;
    }
    // SAFETY: Writing SMC command byte to port 0x304 after BUSY cleared.
    unsafe {
        Port::<u8>::new(SMC_CMD_PORT).write(cmd);
    }
    wait_for_status(
        SMC_STATUS_AWAIT_DATA | SMC_STATUS_BUSY,
        SMC_STATUS_AWAIT_DATA,
    )
}

fn send_byte(val: u8) -> bool {
    if !wait_for_status(
        SMC_STATUS_AWAIT_DATA | SMC_STATUS_BUSY,
        SMC_STATUS_AWAIT_DATA,
    ) {
        return false;
    }
    // SAFETY: Writing SMC payload byte to port 0x300 while AWAIT_DATA is set.
    unsafe {
        Port::<u8>::new(SMC_DATA_PORT).write(val);
    }
    true
}

fn recv_byte() -> Option<u8> {
    if !wait_for_status(SMC_STATUS_DATA_READY, SMC_STATUS_DATA_READY) {
        return None;
    }
    // SAFETY: Reading SMC data byte from port 0x300 while DATA_READY is set.
    let b = unsafe { Port::<u8>::new(SMC_DATA_PORT).read() };
    Some(b)
}

fn send_key(key: &[u8; 4]) -> bool {
    for &b in key {
        if !send_byte(b) {
            return false;
        }
    }
    true
}

fn read_key_info(key: &[u8; 4]) -> Option<KeyInfo> {
    if !send_command(SMC_CMD_GET_KEY_INFO) || !send_key(key) {
        return None;
    }

    let mut raw = [0u8; 6];
    for slot in &mut raw {
        *slot = recv_byte()?;
    }

    Some(KeyInfo {
        data_size: raw[0],
        data_type: [raw[1], raw[2], raw[3], raw[4]],
    })
}

fn read_key_raw(key: &[u8; 4], out: &mut [u8]) -> Option<(usize, [u8; 4])> {
    let info = read_key_info(key)?;
    let len = info.data_size as usize;
    if len == 0 || len > out.len() {
        return None;
    }

    if !send_command(SMC_CMD_READ_BYTES) || !send_key(key) || !send_byte(info.data_size) {
        return None;
    }

    for slot in out.iter_mut().take(len) {
        *slot = recv_byte()?;
    }

    // Check SMC error register (0x00 = OK; 0xFF = bus absent)
    let err = unsafe { Port::<u8>::new(SMC_ERROR_PORT).read() };
    if err != 0x00 && err != 0xFF {
        return None;
    }

    Some((len, info.data_type))
}

/// Pure-integer IEEE-754 float32 -> signed milliunits converter (zero FPU/SSE instructions).
/// Intel MacBook Pro A1707 encodes PSTR/PCPC/PCPG as 4-byte little-endian `flt `.
fn decode_flt_to_milliunits(bytes: [u8; 4]) -> Option<i32> {
    let bits = u32::from_le_bytes(bytes);
    let neg = (bits >> 31) != 0;
    let exp_raw = ((bits >> 23) & 0xFF) as i32;
    let frac = bits & 0x007F_FFFF;

    if exp_raw == 0xFF {
        return None; // NaN or Inf
    }
    if exp_raw == 0 {
        return Some(0); // Zero or subnormal
    }

    let mantissa: u64 = (1u64 << 23) | (frac as u64);
    let scaled: u64 = mantissa * 1_000;
    let shift: i32 = exp_raw - 150; // (exp - 127) - 23

    let mag: u64 = if shift >= 0 {
        if shift >= 24 {
            return None;
        }
        scaled.checked_shl(shift as u32)?
    } else {
        let rshift = (-shift) as u32;
        if rshift >= 64 {
            0
        } else {
            scaled >> rshift
        }
    };

    if mag > i32::MAX as u64 {
        return None;
    }

    let signed = if neg { -(mag as i32) } else { mag as i32 };
    Some(signed)
}

/// Decode common AppleSMC power/sensor formats into integer milliunits (e.g., Watts -> mW).
fn decode_milliunits(buf: &[u8], len: usize, dtype: [u8; 4]) -> Option<i32> {
    match (&dtype, len) {
        (b"flt ", 4) => decode_flt_to_milliunits([buf[0], buf[1], buf[2], buf[3]]),
        (b"sp78", 2) => {
            let v = i16::from_be_bytes([buf[0], buf[1]]) as i32;
            Some((v * 1_000) >> 8)
        }
        (b"fp88", 2) => {
            let v = u16::from_be_bytes([buf[0], buf[1]]) as i32;
            Some((v * 1_000) >> 8)
        }
        (b"fp79", 2) => {
            let v = u16::from_be_bytes([buf[0], buf[1]]) as i32;
            Some((v * 1_000) >> 9)
        }
        (b"fpa6", 2) => {
            let v = u16::from_be_bytes([buf[0], buf[1]]) as i32;
            Some((v * 1_000) >> 6)
        }
        (b"ui16", 2) => Some((u16::from_be_bytes([buf[0], buf[1]]) as i32) * 1_000),
        _ => None,
    }
}

fn read_power_mw(key: &[u8; 4]) -> u32 {
    let mut buf = [0u8; 8];
    if let Some((len, dtype)) = read_key_raw(key, &mut buf) {
        if let Some(mw) = decode_milliunits(&buf, len, dtype) {
            if mw > 0 {
                return mw as u32;
            }
        }
    }
    0
}

fn read_u16_key(key: &[u8; 4]) -> u16 {
    let mut buf = [0u8; 8];
    if let Some((len, dtype)) = read_key_raw(key, &mut buf) {
        match (&dtype, len) {
            (b"ui16", 2) | (b"si16", 2) => return u16::from_be_bytes([buf[0], buf[1]]),
            (b"fpe2", 2) => return u16::from_be_bytes([buf[0], buf[1]]) >> 2,
            (b"flt ", 4) => {
                if let Some(milli) = decode_flt_to_milliunits([buf[0], buf[1], buf[2], buf[3]]) {
                    if milli > 0 {
                        return (milli / 1_000).min(u16::MAX as i32) as u16;
                    }
                }
            }
            _ => {}
        }
    }
    0
}

/// Write a target RPM to AppleSMC fan key `F0Tg` (encoded as `fpe2`).
#[allow(dead_code)]
pub fn set_fan0_target_rpm(rpm: u16) -> bool {
    if read_status() == 0xFF {
        return false;
    }
    let clamped = rpm.clamp(2_160, 5_900);
    let encoded = (clamped << 2).to_be_bytes();
    if !send_command(SMC_CMD_WRITE_BYTES)
        || !send_key(b"F0Tg")
        || !send_byte(2)
        || !send_byte(encoded[0])
        || !send_byte(encoded[1])
    {
        return false;
    }
    wait_for_status(SMC_STATUS_BUSY, 0)
}

/// Probe the AppleSMC LPC controller (`0x300`/`0x304`) and sample key telemetry.
/// Instantly returns `present = false` on QEMU or non-Apple laptops with floating buses.
pub fn probe_and_sample() -> SmcTelemetry {
    let initial_status = read_status();
    if initial_status == 0xFF {
        return SmcTelemetry::default();
    }

    let mut key_buf = [0u8; 4];
    let key_count = match read_key_raw(b"#KEY", &mut key_buf) {
        Some((4, _)) => u32::from_be_bytes(key_buf),
        _ => return SmcTelemetry::default(),
    };

    if key_count == 0 || key_count > 4_096 {
        return SmcTelemetry::default();
    }

    SmcTelemetry {
        present: true,
        key_count,
        pstr_mw: read_power_mw(b"PSTR"),
        pcpc_mw: read_power_mw(b"PCPC"),
        pcpg_mw: read_power_mw(b"PCPG"),
        batt_full_mah: read_u16_key(b"B0FC"),
        batt_rem_mah: read_u16_key(b"B0RM"),
        batt_voltage_mv: read_u16_key(b"B0AV"),
        fan0_actual_rpm: read_u16_key(b"F0Ac"),
        fan0_target_rpm: read_u16_key(b"F0Tg"),
    }
}
