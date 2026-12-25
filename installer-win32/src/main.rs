#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod uefi_bridge;

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke};
use uefi_bridge::{DriveTarget, PayloadCheck, StageOutcome};

// Raven Brand Palette (Sky Blue + Obsidian Black)
const OBSIDIAN_BG: Color32 = Color32::from_rgb(10, 14, 22);
const PANEL_CARD: Color32 = Color32::from_rgb(15, 23, 36);
const HEADER_BG: Color32 = Color32::from_rgb(12, 18, 30);
const SKY_BLUE: Color32 = Color32::from_rgb(14, 165, 233);
const SKY_LIGHT: Color32 = Color32::from_rgb(56, 189, 248);
const EMERALD: Color32 = Color32::from_rgb(52, 211, 153);
const AMBER: Color32 = Color32::from_rgb(251, 191, 36);
const ROSE: Color32 = Color32::from_rgb(251, 113, 133);
const TEXT_MAIN: Color32 = Color32::from_rgb(236, 244, 255);
const TEXT_MUTED: Color32 = Color32::from_rgb(148, 163, 184);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(30, 58, 95);

struct SkyhawkInstallerApp {
    payload: PayloadCheck,
    targets: Vec<DriveTarget>,
    selected_idx: usize,
    outcome: StageOutcome,
}

impl SkyhawkInstallerApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = OBSIDIAN_BG;
        visuals.window_fill = PANEL_CARD;
        visuals.extreme_bg_color = Color32::from_rgb(7, 10, 16);
        visuals.override_text_color = Some(TEXT_MAIN);
        visuals.selection.bg_fill = SKY_BLUE;
        visuals.selection.stroke = Stroke::new(1.0_f32, SKY_LIGHT);
        cc.egui_ctx.set_visuals(visuals);

        let payload_root = uefi_bridge::detect_payload_root();
        let payload = uefi_bridge::validate_payload(&payload_root);
        let targets = uefi_bridge::scan_targets();

        Self {
            payload,
            targets,
            selected_idx: 0,
            outcome: StageOutcome::default(),
        }
    }

    fn refresh_all(&mut self) {
        let root = uefi_bridge::detect_payload_root();
        self.payload = uefi_bridge::validate_payload(&root);
        self.targets = uefi_bridge::scan_targets();
        if self.selected_idx >= self.targets.len() {
            self.selected_idx = 0;
        }
    }
}

fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(14))
}

impl eframe::App for SkyhawkInstallerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Top Raven Brand Header
        egui::TopBottomPanel::top("skyhawk_header")
            .frame(
                egui::Frame::new()
                    .fill(HEADER_BG)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(18, 12)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("skyhawkOS A006")
                            .size(20.0)
                            .strong()
                            .color(TEXT_MAIN),
                    );
                    ui.label(
                        RichText::new("UEFI BOOT-BRIDGE INSTALLER")
                            .size(13.0)
                            .strong()
                            .color(SKY_LIGHT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new("Target: Intel MacBook A1707 / x86_64 UEFI")
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    });
                });
            });

        // Main Wizard Body
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(OBSIDIAN_BG).inner_margin(Margin::same(16)))
            .show(ctx, |ui| {
                // Card 1: Payload Preflight Verification
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("1. A006 PAYLOAD PREFLIGHT")
                                .size(13.0)
                                .strong()
                                .color(SKY_LIGHT),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Re-Scan").clicked() {
                                self.refresh_all();
                            }
                        });
                    });

                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("Source: {}", self.payload.root.display()))
                            .monospace()
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(6.0);

                    let badge = |ui: &mut egui::Ui, ok: bool, label: &str| {
                        let (tag, col) = if ok { ("[OK]", EMERALD) } else { ("[MISSING]", ROSE) };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(tag).monospace().strong().color(col));
                            ui.label(RichText::new(label).monospace().size(12.0).color(TEXT_MAIN));
                        });
                    };

                    badge(
                        ui,
                        self.payload.bootx64_ok,
                        &format!(
                            "EFI/BOOT/BOOTX64.EFI  (MZ UEFI Limine, {} KiB)",
                            self.payload.bootx64_bytes / 1024
                        ),
                    );
                    badge(
                        ui,
                        self.payload.kernel_ok,
                        &format!(
                            "boot/skyhawk-kernel   (ELF64 90% Rust + 10% C++23, {} KiB)",
                            self.payload.kernel_bytes / 1024
                        ),
                    );
                    badge(
                        ui,
                        self.payload.initrd_ok,
                        &format!(
                            "boot/initrd.tar       (USTAR Initrd VFS + Win64 .exe, {} KiB)",
                            self.payload.initrd_bytes / 1024
                        ),
                    );
                    badge(
                        ui,
                        self.payload.config_ok,
                        "boot/limine/limine.conf  (Higher-Half Boot Entry)",
                    );

                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&self.payload.summary)
                            .size(11.5)
                            .color(if self.payload.all_ok() { EMERALD } else { AMBER }),
                    );
                });

                ui.add_space(12.0);

                // Card 2: Safe Destination Picker
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("2. SELECT UEFI STAGING DESTINATION")
                                .size(13.0)
                                .strong()
                                .color(SKY_LIGHT),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Refresh USB Drives").clicked() {
                                self.targets = uefi_bridge::scan_targets();
                                if self.selected_idx >= self.targets.len() {
                                    self.selected_idx = 0;
                                }
                            }
                        });
                    });

                    ui.add_space(6.0);
                    for (idx, target) in self.targets.iter().enumerate() {
                        let selected = self.selected_idx == idx;
                        let text = RichText::new(&target.label)
                            .monospace()
                            .size(12.0)
                            .color(if selected { SKY_LIGHT } else { TEXT_MAIN });
                        if ui.radio(selected, text).clicked() {
                            self.selected_idx = idx;
                        }
                    }

                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Safety Guarantee: Non-destructive file copy only. Internal fixed drives (C:\\) are blocked from flashing and no partitions are formatted.",
                        )
                        .size(11.0)
                        .color(TEXT_MUTED),
                    );
                });

                ui.add_space(12.0);

                // Card 3: Action Bar & Read-Back Verification Log
                card_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let can_stage =
                            self.payload.all_ok() && !self.targets.is_empty();
                        let btn = egui::Button::new(
                            RichText::new("Stage & Verify skyhawkOS A006")
                                .size(13.5)
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(if can_stage { SKY_BLUE } else { BORDER_SUBTLE })
                        .min_size(egui::vec2(250.0, 34.0));

                        if ui.add_enabled(can_stage, btn).clicked() {
                            let target = &self.targets[self.selected_idx];
                            self.outcome = uefi_bridge::stage_uefi_payload(
                                &self.payload.root,
                                &target.root_path,
                                target.is_removable,
                            );
                        }

                        if self.outcome.finished {
                            let (status_txt, status_col) = if self.outcome.success {
                                (
                                    format!(
                                        "VERIFIED: {} files ({} KiB) -> {}",
                                        self.outcome.files_written,
                                        self.outcome.total_bytes / 1024,
                                        self.outcome.target_root.display()
                                    ),
                                    EMERALD,
                                )
                            } else {
                                ("STAGING FAILED — see log below".to_string(), ROSE)
                            };
                            ui.label(RichText::new(status_txt).strong().size(12.0).color(status_col));
                        }
                    });

                    ui.add_space(8.0);
                    egui::ScrollArea::vertical()
                        .max_height(155.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if self.outcome.logs.is_empty() {
                                ui.label(
                                    RichText::new(
                                        "Ready. Test with 'Local Dry-Run Preview' first, or plug in a FAT32 USB stick, click 'Refresh USB Drives', and stage for MacBook Option-key UEFI boot.",
                                    )
                                    .monospace()
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                                );
                            } else {
                                for line in &self.outcome.logs {
                                    let col = if line.starts_with("[OK") || line.starts_with("[DONE")
                                    {
                                        EMERALD
                                    } else if line.starts_with("[FAIL") || line.starts_with("[BLOCK")
                                    {
                                        ROSE
                                    } else if line.starts_with("[WARN") {
                                        AMBER
                                    } else {
                                        TEXT_MAIN
                                    };
                                    ui.label(RichText::new(line).monospace().size(11.5).color(col));
                                }
                            }
                        });
                });
            });
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([780.0, 560.0])
            .with_min_inner_size([700.0, 500.0]),
        ..Default::default()
    };

    eframe::run_native(
        "skyhawkOS A006 Setup",
        options,
        Box::new(|cc| Ok(Box::new(SkyhawkInstallerApp::new(cc)))),
    )
}