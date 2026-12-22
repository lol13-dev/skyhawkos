#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    // Raven Brand Palette (Sky Blue -> Obsidian Black)
    pub const OBSIDIAN: Self = Self::new(9, 13, 22);
    pub const TOPBAR_BG: Self = Self::new(11, 17, 29);
    pub const PANEL_BG: Self = Self::new(10, 16, 28);
    pub const TITLEBAR_BG: Self = Self::new(14, 24, 42);
    pub const BORDER: Self = Self::new(30, 64, 102);
    pub const BORDER_GLOW: Self = Self::new(56, 189, 248);

    pub const SKY_BLUE: Self = Self::new(56, 189, 248);
    pub const SKY_DEEP: Self = Self::new(14, 165, 233);
    pub const EMERALD: Self = Self::new(52, 211, 153);
    pub const AMBER: Self = Self::new(251, 191, 36);
    pub const ROSE: Self = Self::new(251, 113, 133);
    pub const TEXT_MAIN: Self = Self::new(234, 242, 255);
    pub const TEXT_MUTED: Self = Self::new(148, 163, 184);
}