# Apple T1 Touch ID Enabler Project — MoU, Status & Daily Report (`v0.9.10.p`)

- **Date:** Thursday, December 24, 2026
- **Current Version:** `v0.9.10.p` (Provisional Pre-RC / Sleep & Hibernate R&D Checkpoint)
- **Target Hardware:** MacBook Pro 15" A1707 (Apple T1 `CPID:8002`, BridgeOS `14Y910`)
- **Operating System:** Windows 10 x64 (Boot Camp)

---

## 1. Current System State (`v0.9.10.p`)

| Component | Version / Binding | Live Status | Role & Notes |
| --- | --- | --- | --- |
| **Touch ID WBDI & Core** | `t1_touchid_wbdi.dll` (`oem24.inf`, C17 + Rust `core_rust`) | **Working (Production-Ready)** | Native Windows Hello sign-in, single-touch `Win + L`, UAC elevation, 3-finger quota, GUI `Remove` (`0x0007` → `0x0D`), and Ghidra Release x64 audit complete. |
| **T1 Hardware Bridge** | `T1TouchIDBridge` (`t1_live_bridge.py`, LocalSystem SCM) | **Working (Production-Ready)** | Serves `\\.\pipe\TouchIDBridge`, CDC-NCM IPv6 (`MI_04`/`MI_05`), `bkremoted:52032`, `xartstoraged:61500` (`record.xart`), `FSCl` calibration, and `MI_07` SEP keybag `-501` / `0x40` restore. |
| **FaceTime HD Camera** | `MI_00` (`oem85.inf`, `t1_camera_mfsource.dll` / DirectShow) | **Working (Production-Ready)** | 1280×720 low-latency UWP Windows Camera (dual-thread reader, IDR resync) coexisting cleanly with Touch ID in USB Config 2. |
| **Driver Protection** | `AppleT1SystemProtection` + `DenyDeviceIDs` | **Active (`RUNNING`)** | Locks all 7 child rules + `PID_8600` composite parent (`oem5.inf`) against Windows Update driver overwrites. |
| **Sleep/Hibernate Stack** | `t1_wake_frst.sys` (`oem87.inf`), `t1_iboot_winusb.inf` (`oem89.inf`), `T1SleepRecoverySvc` | **Installed (R&D Only)** | Passive on cold boot; hardware `FRST()` + `combined.memboot` (`30,725,398` B) works, but ~57 s wake latency and `WbioSrvc`/pipe wake contention keep it out of `v1.0.x`. |
| **Power Configuration** | Windows Power Plan + Control Panel | **Locked (Daily Driver)** | Sleep, Hibernate, and Fast Startup (`HiberbootEnabled = 0`) disabled/hidden; lid close set to **Do nothing**; Display-Off Idle keeps `PID_8600` live for instant Touch ID. |

---

## 2. Project Memorandum of Understanding (MoU)

This MoU defines the scope, non-negotiable technical guardrails, and user disclosures governing the release of `v1.0.x` and ongoing `v1.1.0+` R&D.

### 2.1 Release Boundary & Scope
- **Stable Track (`v1.0.0-RC` → `v1.0.1`):** Ship a clean, reproducible Windows 10 x64 Boot Camp Touch ID + FaceTime HD Camera package built around **Cold Boot + Display-Off Idle**.
- **R&D Track (`v1.1.0+`):** Keep **S3 Sleep / S4 Hibernate** strictly separated as R&D until `WbioSrvc` / Named Pipe wake deadlocks are fixed at the source and validated off the primary daily-driver MacBook.

### 2.2 Non-Negotiable Technical Guardrails
1. **State & Anti-Replay Preservation:** Never delete, overwrite, or force re-enrollment on `C:\ProgramData\T1TouchIDBridge\t1_state\` (`catacomb_master.bin`, `catacomb_501.bin`, `keybag.state`) or `fdr_backup\` (`FDRData`, `record.xart`, `volume.uuid`).
2. **Composite Parent & EFI Integrity:** Never replace the `USB\VID_05AC&PID_8600` composite parent driver (`usbccgp.sys` / `oem5.inf`) or mutate the Apple EFI partition at runtime.
3. **Build & Signing Standards:** Maintain `HiberbootEnabled = 0` (Fast Startup off) and preserve `/std:c17 /W4 /WX /O2 /INTEGRITYCHECK` + `CN=T1TouchIDBridgeLocal` signing for any C17 DLL rebuild.
4. **Simulation-First Rule:** Validate new power, PnP, or Named Pipe concurrency changes in Python harnesses (`sim_option_b_recovery.py` or a pipe stress fuzzer) before deploying to live Windows drivers.

### 2.3 User & Hardware Disclosures
- **Pre-Install Transparency:** Users must be informed via `docs/PRE_INSTALL_SLEEP_HIBERNATE_REPORT.md` that BridgeOS lives in volatile T1 RAM, S3/S4 sleep drops `PID_8600` on A1707, and dual-booting macOS Touch ID advances the hardware `record.xart` anti-replay counter.
- **Thermal / Backpack Safety:** When **When I close the lid** is set to **Do nothing**, users must always click **Start → Power → Shut down** before placing the MacBook into a bag, sleeve, or enclosed case.
- **Daily-Driver Preservation:** Minimize unnecessary lid cycling and kernel S3/S4 stress testing on the primary A1707; reserve heavy live kernel soak tests for Python simulation or a dedicated used **A1706/A1707** test bench.

---

## 3. Versioning & Milestone Roadmap

| Version | Phase / Milestone | Status | Key Deliverables & Scope |
| --- | --- | --- | --- |
| **`v0.1.0 – v0.4.0`** | Phases 1–4: Rust FFI & C17 WBDI Driver | **Complete** | `core_rust` (`T1BI v1.0`, CRC-32, `zeroize`), signed C17 `t1_touchid_wbdi.dll` (`/INTEGRITYCHECK`, CFG), `oem24.inf`, 5/5 E2E pipe tests. |
| **`v0.5.0 – v0.6.0`** | Phases 5–6: USB Config 2, xART & SEP Catacombs | **Complete** | `OriginalConfigurationValue = 1`, `FSCl` calibration, user-space CDC-NCM + IPv6 (`bkremoted:52032`, `xartstoraged:61500`), keybag `-501` unlock (`0x18`), live enrollment & `0x40` restore. |
| **`v0.7.0 – v0.8.0`** | Phases 7A–7B & 8: Windows Hello, UAC & Audit | **Complete** | Windows Hello Fingerprint & UAC prompts, `HiberbootEnabled = 0`, locked-down `C:\ProgramData\T1TouchIDBridge` ACLs, Release x64 Ghidra audit (`re_report.md`). |
| **`v0.9.1 – v0.9.3`** | Phases 7C-1 to 7C-3: Native SCM & Cold Boot | **Complete** | Native `T1TouchIDBridge` service + `WbioSrvc` dependency, 120 s cold-boot unlock, bounded 2.0 s single-touch cache, clean PIN fast-fail when `PID_8600` drops. |
| **`v0.9.4.p`** | Phase 7C-4 + Camera Coexistence | **Complete** | Multi-finger storage expansion + FaceTime HD Camera (`MI_00`) via DirectShow and low-latency UWP Frame Server (`t1_camera_mfsource.dll`). |
| **`v0.9.5 – v0.9.9`** | Driver Protection & Stabilization | **Complete** | `AppleT1SystemProtection` service + `DenyDeviceIDs` policy lock protecting signed WinUSB bindings on `PID_8600` against Windows Update overwrites. |
| **`v0.9.10.p`** | **Sleep/Hibernate R&D & Pre-Install Docs** | **Current (R&D)** | `apple-t1-sleep-recovery` prototype (`t1_wake_frst.sys`, `t1_iboot_winusb.inf`, `combined.memboot`, `t1_biometric_rearm.py`) + `docs/PRE_INSTALL_SLEEP_HIBERNATE_REPORT.md`. Daily use relies on **Display-Off Idle**. |
| **`v1.0.0-RC`** | Phase 9A: Polish & Automated Installer | **Next** | Log rotation (`RotatingFileHandler`), `ProgramData` backup pruning, refreshed `.cat` & Ghidra audit, one-click installer/uninstaller (with built-in "Prevent Sleep/Hibernate" power preset), and macOS/Windows dual-boot `record.xart` runbook. |
| **`v1.0.1`** | Phase 9B: Stable Production Release | **Target Final** | Zero-bug regression sign-off across cold boot, `Win + L`, UAC, multi-finger, FaceTime Camera, and Display-Off Idle workflow. |
| **`v1.1.0+`** | Phase 10: Sleep/Hibernate Graduation & Extras | **Future R&D** | Root-fix `sensor_adapter.c:536` (`INFINITE` wait) and `sensor_server.py` `WinError=231` pipe contention; investigate true S3 T1 keep-alive (`SOCW(1)` / xHCI power) or cut the ~55 s `AppleSOC.sys` wake delay; optional Touch Bar & Windows 11 support. |

---

## 4. Daily Engineering Report — December 24, 2026

### 4.1 Driver Stack & Cold-Boot Verification
- Verified `t1_wake_frst.sys` cleanly layered under `AppleSOC.sys` on `ACPI\APP7777` in Device Manager.
- Verified both `t1_iboot_winusb.inf` v`1.0.0.1` interfaces (`MI_00` Control, `MI_01` Bulk Data) bound to `PID_1281` (expected Code 45 while BridgeOS is active in `PID_8600`).
- Confirmed cold boot remained completely passive (`FrstCount=0`, `PID_1281 Seen : False`, all 8 `PID_8600` interfaces `OK`, `DenyDeviceIDs` intact).

### 4.2 Root-Cause Diagnosis of Post-Sleep / Post-Hibernate Touch ID Failure
- Confirmed hardware recovery succeeded on both S3 (`20:46`) and S4 (`21:09`): `FRST()` → `PID_1281` → 0.80–0.85 s `combined.memboot` upload → all 8 `PID_8600` interfaces `OK` → `T1TouchIDBridge` restored `FSCl`, `record.xart`, keybag `-501`, and enrolled finger `1afa222af30c...`.
- Isolated the two software deadlocks behind *"Something went wrong"*:
  1. `WbioSrvc` wedged in `Stop Pending` (`sensor_adapter.c:536` `WaitForSingleObject(hThread, INFINITE)` during wake aborts).
  2. `\\.\pipe\TouchIDBridge` locked returning `WinError=231` (`ERROR_PIPE_BUSY`).

### 4.3 Post-Recovery Rearm, Documentation & Daily-Driver Power Lock
- Implemented and hooked `t1_biometric_rearm.py` into `t1_sleep_recovery_worker.py` and `Install-T1SleepRecovery.ps1`.
- Verified an awake end-to-end rearm in **2.57 s** (`T1TouchIDBridge` running, `pipe_ok=True err=0`, `WbioSrvc` running), followed by a live `Win + L` Touch ID unlock (`LIVE TOUCH ID MATCHED`, Events `1004`/`1605`/`1702`).
- Authored `docs/PRE_INSTALL_SLEEP_HIBERNATE_REPORT.md` documenting A1707 Sleep/Hibernate expectations before installation.
- Locked Windows Power Options (Fast Startup off, Sleep/Hibernate hidden from Start Power menu, Lid Close set to **Do nothing**) so `v0.9.10.p` remains stable for daily use while S3/S4 stays in R&D.