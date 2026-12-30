//! The color themes, the accents, and which of them is showing.
//!
//! A theme sets the surfaces, lines and text; an accent sets selection and
//! focus. The state colors in [`super::role`] (record, mute, solo, play, loop,
//! monitor), the meters and the track colors are the same everywhere, so a red
//! button means the same thing in every theme.

use std::cell::Cell;

use eframe::egui::Color32;
use serde::{Deserialize, Serialize};

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Surfaces and text, read through [`super::palette`].
pub(crate) struct Surfaces {
    pub bg0: Color32,
    pub canvas: Color32,
    pub canvas_alt: Color32,
    pub bg1: Color32,
    pub card: Color32,
    pub bg2: Color32,
    pub bg3: Color32,
    pub bg4: Color32,
    pub text: Color32,
    pub text_muted: Color32,
    pub well: Color32,
    pub well_raised: Color32,
    pub strip_border: Color32,
    pub text_faint: Color32,
    pub text_bright: Color32,
    pub text_dim: Color32,
    pub line: Color32,
    pub line_soft: Color32,
    pub lane_divider: Color32,
    pub sunken: Color32,
    pub header: Color32,
    pub lane_header: Color32,
    pub master_lane_header: Color32,
    pub selected_row: Color32,
    pub spacer: Color32,
    pub master_edge: Color32,
    pub muted_fill: Color32,
    pub disabled: Color32,
}

/// Editor grids, read through [`super::grid`].
pub(crate) struct Grid {
    pub row: Color32,
    pub row_c: Color32,
    pub row_black: Color32,
    pub row_root: Color32,
    pub row_in_scale: Color32,
    pub row_off_scale: Color32,
    pub major_line: Color32,
    pub minor_line: Color32,
    pub bar_line: Color32,
    pub beat_line: Color32,
    pub sub_line: Color32,
    pub lane: Color32,
    pub lane_selected: Color32,
    pub lane_alt: Color32,
    pub take_alt: Color32,
    pub ruler: Color32,
    pub ruler_text: Color32,
    pub ruler_bar: Color32,
    pub ruler_beat: Color32,
}

pub(crate) struct Colors {
    pub surfaces: Surfaces,
    pub grid: Grid,
    /// Well behind the audio clip editor's waveform.
    pub wave_well: Color32,
}

/// Selection, focus and the main button, read through [`super::role`].
pub(crate) struct AccentColors {
    pub accent: Color32,
    pub accent_hover: Color32,
    /// Ink on a button filled with `accent`.
    pub on_primary: Color32,
    /// Fill of selected segments and switches that are on, and its ink.
    pub primary_container: Color32,
    pub on_primary_container: Color32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) enum Theme {
    /// Neutral grey, a step lighter, for bright rooms.
    Graphite,
    /// Warm charcoal.
    Ember,
    /// Deep forest green.
    Pine,
    /// Dark aubergine.
    Plum,
    /// Cool slate navy, the original look. Also stands in for a theme that a
    /// newer version saved and this one does not know.
    #[default]
    #[serde(other)]
    Midnight,
}

impl Theme {
    pub const ALL: [Self; 5] = [
        Self::Midnight,
        Self::Graphite,
        Self::Ember,
        Self::Pine,
        Self::Plum,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Midnight => "Midnight",
            Self::Graphite => "Graphite",
            Self::Ember => "Ember",
            Self::Pine => "Pine",
            Self::Plum => "Plum",
        }
    }

    /// The accent this theme was drawn with.
    pub fn own_accent(self) -> Accent {
        match self {
            Self::Midnight => Accent::Blue,
            Self::Graphite => Accent::Ice,
            Self::Ember => Accent::Apricot,
            Self::Pine => Accent::Bone,
            Self::Plum => Accent::Rose,
        }
    }

    pub fn colors(self) -> &'static Colors {
        match self {
            Self::Midnight => &MIDNIGHT,
            Self::Graphite => &GRAPHITE,
            Self::Ember => &EMBER,
            Self::Pine => &PINE,
            Self::Plum => &PLUM,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Accent {
    Ice,
    Apricot,
    Bone,
    Rose,
    #[serde(other)]
    Blue,
}

impl Accent {
    pub const ALL: [Self; 5] = [Self::Blue, Self::Ice, Self::Apricot, Self::Bone, Self::Rose];

    pub fn name(self) -> &'static str {
        match self {
            Self::Blue => "Blue",
            Self::Ice => "Ice",
            Self::Apricot => "Apricot",
            Self::Bone => "Bone",
            Self::Rose => "Rose",
        }
    }

    pub fn colors(self) -> &'static AccentColors {
        match self {
            Self::Blue => &BLUE,
            Self::Ice => &ICE,
            Self::Apricot => &APRICOT,
            Self::Bone => &BONE,
            Self::Rose => &ROSE,
        }
    }
}

/// What the user picked in View > Appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Appearance {
    pub theme: Theme,
    /// `None` follows the theme.
    pub accent: Option<Accent>,
}

impl Appearance {
    pub fn accent(self) -> Accent {
        self.accent.unwrap_or_else(|| self.theme.own_accent())
    }
}

thread_local! {
    // The interface draws on one thread, and each test gets its own.
    static ACTIVE: Cell<Appearance> = const {
        Cell::new(Appearance { theme: Theme::Midnight, accent: None })
    };
}

pub(crate) fn active() -> Appearance {
    ACTIVE.get()
}

pub(super) fn activate(appearance: Appearance) {
    ACTIVE.set(appearance);
}

pub(super) fn colors() -> &'static Colors {
    active().theme.colors()
}

pub(super) fn accent_colors() -> &'static AccentColors {
    active().accent().colors()
}

static BLUE: AccentColors = AccentColors {
    accent: rgb(138, 180, 248),
    accent_hover: rgb(168, 199, 250),
    on_primary: rgb(6, 46, 111),
    primary_container: rgb(52, 82, 130),
    on_primary_container: rgb(238, 244, 255),
};

static ICE: AccentColors = AccentColors {
    accent: rgb(141, 208, 231),
    accent_hover: rgb(169, 222, 241),
    on_primary: rgb(0, 53, 72),
    primary_container: rgb(37, 99, 119),
    on_primary_container: rgb(235, 245, 249),
};

static APRICOT: AccentColors = AccentColors {
    accent: rgb(241, 171, 136),
    accent_hover: rgb(248, 191, 163),
    on_primary: rgb(80, 27, 0),
    primary_container: rgb(126, 72, 43),
    on_primary_container: rgb(251, 241, 237),
};

static BONE: AccentColors = AccentColors {
    accent: rgb(221, 216, 197),
    accent_hover: rgb(236, 232, 217),
    on_primary: rgb(50, 46, 31),
    primary_container: rgb(102, 99, 90),
    on_primary_container: rgb(246, 244, 235),
};

static ROSE: AccentColors = AccentColors {
    accent: rgb(241, 159, 181),
    accent_hover: rgb(248, 181, 198),
    on_primary: rgb(80, 21, 42),
    primary_container: rgb(130, 63, 84),
    on_primary_container: rgb(251, 240, 243),
};

static MIDNIGHT: Colors = Colors {
    surfaces: Surfaces {
        bg0: rgb(14, 17, 23),
        canvas: rgb(13, 16, 23),
        canvas_alt: rgb(17, 21, 30),
        bg1: rgb(21, 24, 30),
        card: rgb(27, 32, 44),
        bg2: rgb(33, 38, 48),
        bg3: rgb(43, 49, 61),
        bg4: rgb(51, 61, 79),
        text: rgb(228, 233, 241),
        text_muted: rgb(177, 187, 202),
        well: rgb(18, 22, 28),
        well_raised: rgb(28, 33, 42),
        strip_border: rgb(44, 50, 62),
        text_faint: rgb(146, 156, 176),
        text_bright: rgb(224, 232, 242),
        text_dim: rgb(155, 168, 185),
        line: rgb(42, 48, 60),
        line_soft: rgb(64, 72, 86),
        lane_divider: rgb(40, 46, 58),
        sunken: rgb(24, 28, 36),
        header: rgb(30, 35, 44),
        lane_header: rgb(32, 38, 48),
        master_lane_header: rgb(28, 38, 46),
        selected_row: rgb(40, 48, 62),
        spacer: rgb(26, 30, 38),
        master_edge: rgb(76, 118, 162),
        muted_fill: rgb(66, 72, 82),
        disabled: rgb(76, 82, 92),
    },
    grid: Grid {
        row: rgb(20, 24, 31),
        row_c: rgb(24, 29, 38),
        row_black: rgb(14, 17, 23),
        row_root: rgb(33, 42, 58),
        row_in_scale: rgb(23, 28, 37),
        row_off_scale: rgb(11, 13, 18),
        major_line: rgb(74, 85, 106),
        minor_line: rgb(42, 49, 62),
        bar_line: rgb(112, 126, 152),
        beat_line: rgb(72, 82, 102),
        sub_line: rgb(46, 53, 67),
        lane: rgb(15, 18, 25),
        lane_selected: rgb(24, 29, 38),
        lane_alt: rgb(19, 22, 30),
        take_alt: rgb(20, 24, 32),
        ruler: rgb(30, 38, 50),
        ruler_text: rgb(192, 204, 220),
        ruler_bar: rgb(108, 122, 144),
        ruler_beat: rgb(56, 64, 78),
    },
    wave_well: rgb(20, 26, 32),
};

static GRAPHITE: Colors = Colors {
    surfaces: Surfaces {
        bg0: rgb(28, 28, 30),
        canvas: rgb(27, 27, 29),
        canvas_alt: rgb(32, 33, 35),
        bg1: rgb(35, 36, 37),
        card: rgb(43, 44, 47),
        bg2: rgb(49, 50, 53),
        bg3: rgb(60, 62, 65),
        bg4: rgb(72, 74, 78),
        text: rgb(247, 248, 249),
        text_muted: rgb(199, 200, 204),
        well: rgb(33, 33, 35),
        well_raised: rgb(44, 45, 47),
        strip_border: rgb(61, 63, 66),
        text_faint: rgb(167, 170, 174),
        text_bright: rgb(245, 246, 248),
        text_dim: rgb(179, 181, 185),
        line: rgb(59, 61, 63),
        line_soft: rgb(84, 85, 88),
        lane_divider: rgb(57, 59, 61),
        sunken: rgb(39, 40, 42),
        header: rgb(46, 47, 49),
        lane_header: rgb(49, 50, 52),
        master_lane_header: rgb(48, 49, 51),
        selected_row: rgb(59, 61, 64),
        spacer: rgb(41, 42, 44),
        master_edge: rgb(100, 137, 151),
        muted_fill: rgb(84, 85, 88),
        disabled: rgb(94, 95, 98),
    },
    grid: Grid {
        row: rgb(35, 36, 37),
        row_c: rgb(40, 41, 43),
        row_black: rgb(28, 28, 30),
        row_root: rgb(53, 54, 58),
        row_in_scale: rgb(39, 40, 42),
        row_off_scale: rgb(24, 24, 25),
        major_line: rgb(96, 99, 103),
        minor_line: rgb(60, 62, 65),
        bar_line: rgb(137, 139, 145),
        beat_line: rgb(93, 96, 100),
        sub_line: rgb(64, 66, 69),
        lane: rgb(29, 29, 31),
        lane_selected: rgb(40, 41, 43),
        lane_alt: rgb(33, 34, 36),
        take_alt: rgb(35, 36, 38),
        ruler: rgb(48, 50, 53),
        ruler_text: rgb(215, 217, 221),
        ruler_bar: rgb(132, 135, 140),
        ruler_beat: rgb(75, 77, 80),
    },
    wave_well: rgb(36, 37, 39),
};

static EMBER: Colors = Colors {
    surfaces: Surfaces {
        bg0: rgb(23, 19, 16),
        canvas: rgb(22, 18, 15),
        canvas_alt: rgb(29, 22, 19),
        bg1: rgb(30, 26, 24),
        card: rgb(41, 33, 29),
        bg2: rgb(46, 39, 36),
        bg3: rgb(58, 50, 46),
        bg4: rgb(74, 61, 54),
        text: rgb(240, 234, 231),
        text_muted: rgb(197, 186, 181),
        well: rgb(28, 23, 21),
        well_raised: rgb(41, 34, 31),
        strip_border: rgb(59, 51, 47),
        text_faint: rgb(169, 155, 148),
        text_bright: rgb(240, 232, 228),
        text_dim: rgb(179, 166, 160),
        line: rgb(57, 49, 45),
        line_soft: rgb(83, 72, 67),
        lane_divider: rgb(55, 47, 43),
        sunken: rgb(35, 29, 27),
        header: rgb(43, 36, 33),
        lane_header: rgb(46, 39, 35),
        master_lane_header: rgb(45, 38, 34),
        selected_row: rgb(58, 48, 43),
        spacer: rgb(37, 31, 29),
        master_edge: rgb(153, 112, 91),
        muted_fill: rgb(80, 73, 70),
        disabled: rgb(90, 83, 80),
    },
    grid: Grid {
        row: rgb(30, 25, 23),
        row_c: rgb(37, 30, 27),
        row_black: rgb(23, 19, 16),
        row_root: rgb(53, 42, 36),
        row_in_scale: rgb(36, 29, 26),
        row_off_scale: rgb(18, 15, 13),
        major_line: rgb(99, 84, 77),
        minor_line: rgb(59, 50, 45),
        bar_line: rgb(142, 124, 115),
        beat_line: rgb(96, 82, 75),
        sub_line: rgb(64, 54, 49),
        lane: rgb(24, 20, 17),
        lane_selected: rgb(37, 30, 27),
        lane_alt: rgb(29, 24, 21),
        take_alt: rgb(31, 25, 23),
        ruler: rgb(47, 38, 34),
        ruler_text: rgb(215, 203, 197),
        ruler_bar: rgb(136, 120, 112),
        ruler_beat: rgb(75, 64, 59),
    },
    wave_well: rgb(32, 27, 24),
};

static PINE: Colors = Colors {
    surfaces: Surfaces {
        bg0: rgb(14, 20, 18),
        canvas: rgb(12, 20, 17),
        canvas_alt: rgb(15, 25, 22),
        bg1: rgb(21, 28, 25),
        card: rgb(24, 37, 33),
        bg2: rgb(32, 43, 39),
        bg3: rgb(41, 54, 50),
        bg4: rgb(47, 68, 61),
        text: rgb(228, 236, 233),
        text_muted: rgb(175, 192, 186),
        well: rgb(18, 25, 23),
        well_raised: rgb(27, 37, 34),
        strip_border: rgb(42, 55, 51),
        text_faint: rgb(141, 163, 155),
        text_bright: rgb(224, 236, 231),
        text_dim: rgb(153, 173, 166),
        line: rgb(40, 53, 49),
        line_soft: rgb(62, 78, 72),
        lane_divider: rgb(38, 51, 47),
        sunken: rgb(23, 32, 29),
        header: rgb(29, 39, 36),
        lane_header: rgb(31, 43, 39),
        master_lane_header: rgb(30, 41, 38),
        selected_row: rgb(38, 54, 48),
        spacer: rgb(25, 34, 31),
        master_edge: rgb(136, 138, 126),
        muted_fill: rgb(66, 77, 73),
        disabled: rgb(76, 87, 83),
    },
    grid: Grid {
        row: rgb(20, 28, 25),
        row_c: rgb(23, 33, 30),
        row_black: rgb(14, 20, 18),
        row_root: rgb(29, 48, 42),
        row_in_scale: rgb(22, 32, 29),
        row_off_scale: rgb(11, 16, 14),
        major_line: rgb(69, 93, 85),
        minor_line: rgb(40, 55, 50),
        bar_line: rgb(105, 135, 125),
        beat_line: rgb(67, 90, 82),
        sub_line: rgb(43, 59, 54),
        lane: rgb(14, 22, 19),
        lane_selected: rgb(23, 33, 30),
        lane_alt: rgb(17, 26, 23),
        take_alt: rgb(19, 28, 25),
        ruler: rgb(29, 43, 38),
        ruler_text: rgb(191, 209, 202),
        ruler_bar: rgb(104, 129, 120),
        ruler_beat: rgb(54, 70, 64),
    },
    wave_well: rgb(21, 29, 26),
};

static PLUM: Colors = Colors {
    surfaces: Surfaces {
        bg0: rgb(22, 18, 25),
        canvas: rgb(21, 17, 25),
        canvas_alt: rgb(27, 21, 31),
        bg1: rgb(29, 25, 32),
        card: rgb(40, 31, 45),
        bg2: rgb(45, 38, 49),
        bg3: rgb(57, 48, 62),
        bg4: rgb(71, 58, 79),
        text: rgb(238, 233, 242),
        text_muted: rgb(195, 184, 202),
        well: rgb(27, 22, 30),
        well_raised: rgb(39, 33, 43),
        strip_border: rgb(58, 49, 63),
        text_faint: rgb(166, 152, 175),
        text_bright: rgb(238, 230, 243),
        text_dim: rgb(176, 164, 185),
        line: rgb(56, 47, 61),
        line_soft: rgb(80, 70, 87),
        lane_divider: rgb(54, 45, 59),
        sunken: rgb(34, 28, 37),
        header: rgb(41, 35, 45),
        lane_header: rgb(45, 37, 49),
        master_lane_header: rgb(43, 36, 48),
        selected_row: rgb(56, 46, 63),
        spacer: rgb(36, 30, 40),
        master_edge: rgb(153, 105, 122),
        muted_fill: rgb(79, 72, 84),
        disabled: rgb(89, 82, 94),
    },
    grid: Grid {
        row: rgb(29, 24, 33),
        row_c: rgb(35, 29, 39),
        row_black: rgb(22, 18, 25),
        row_root: rgb(51, 39, 58),
        row_in_scale: rgb(34, 28, 38),
        row_off_scale: rgb(18, 14, 20),
        major_line: rgb(96, 81, 106),
        minor_line: rgb(57, 48, 63),
        bar_line: rgb(138, 120, 150),
        beat_line: rgb(93, 79, 102),
        sub_line: rgb(61, 52, 68),
        lane: rgb(23, 19, 27),
        lane_selected: rgb(35, 29, 39),
        lane_alt: rgb(28, 22, 31),
        take_alt: rgb(30, 24, 33),
        ruler: rgb(45, 36, 51),
        ruler_text: rgb(212, 200, 220),
        ruler_bar: rgb(133, 117, 143),
        ruler_beat: rgb(72, 62, 79),
    },
    wave_well: rgb(31, 26, 34),
};
