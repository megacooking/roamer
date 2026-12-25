//! How the host encodes video, as its owner has set it.
//!
//! [`Settings`] is what the agent stores and gives to whatever encodes. [`settings`]
//! describes each of them once, for the command, the window and the documentation.

use std::{collections::VecDeque, fmt};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How a video is compressed. The newer ones take fewer bits for the same picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Codec {
    /// Every viewer and every host knows it.
    H264,
    Hevc,
    Av1,
}

impl Codec {
    pub const ALL: [Self; 3] = [Self::H264, Self::Hevc, Self::Av1];

    /// For programs.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
        }
    }

    /// What people call it.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
        }
    }

    /// The owner gives a quantizer from 0 to 51, as H.264 and HEVC have it. Returns what
    /// looks about the same on a scale of AV1 that ends with `worst`.
    #[must_use]
    pub fn quantizer(self, qp: u32, worst: u32) -> u32 {
        match self {
            Self::H264 | Self::Hevc => qp,
            Self::Av1 => (qp * worst + WORST / 2) / WORST,
        }
    }
}

impl fmt::Display for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.title())
    }
}

/// Which codec the owner wants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodecChoice {
    /// The best one that is smooth on both computers.
    #[default]
    Automatic,
    H264,
    Hevc,
    Av1,
}

impl CodecChoice {
    /// Nothing leaves it to the encoder and the viewer.
    #[must_use]
    pub fn codec(self) -> Option<Codec> {
        match self {
            Self::Automatic => None,
            Self::H264 => Some(Codec::H264),
            Self::Hevc => Some(Codec::Hevc),
            Self::Av1 => Some(Codec::Av1),
        }
    }
}

/// How an encoder decides how much a picture may lose.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RateControl {
    /// Every picture looks equally good, and takes the bits that it needs. A GPU on Linux
    /// keeps to the highest bitrate, too.
    #[default]
    Quality,
    Constant,
    Variable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Preset {
    /// What suits the encoder best without delay.
    #[default]
    Automatic,
    Slowest,
    Slower,
    Slow,
    Medium,
    Fast,
    Faster,
    Fastest,
}

impl Preset {
    /// From 1 for the slowest to 7 for the fastest.
    #[must_use]
    pub fn speed(self) -> Option<u8> {
        Some(match self {
            Self::Automatic => return None,
            Self::Slowest => 1,
            Self::Slower => 2,
            Self::Slow => 3,
            Self::Medium => 4,
            Self::Fast => 5,
            Self::Faster => 6,
            Self::Fastest => 7,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    #[default]
    Automatic,
    Baseline,
    Main,
    High,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Coder {
    #[default]
    Automatic,
    Cabac,
    Cavlc,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Switch {
    #[default]
    Automatic,
    Off,
    On,
}

/// Everything about video that the owner can set. The names are those of [`settings`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    pub codec: CodecChoice,
    pub rate_control: RateControl,
    /// The quantizer. Lower is better and larger.
    pub qp: u32,
    /// In kbit/s, for each window.
    pub bitrate: u32,
    pub max_bitrate: u32,
    /// In milliseconds.
    pub buffer: u32,
    pub min_qp: u32,
    pub max_qp: u32,
    pub preset: Preset,
    pub b_frames: u32,
    /// How many pictures there are from one that stands for itself to the next. With 0,
    /// only the first one does.
    pub keyframe_interval: u32,
    pub profile: Profile,
    pub coder: Coder,
    /// 0 leaves it to the encoder, as in the ones below.
    pub references: u32,
    pub adaptive_quantization: Switch,
    /// How many pictures the encoder looks ahead.
    pub lookahead: u32,
    pub threads: u32,
    /// Options of the encoder itself: `name=value`, with spaces in between.
    pub options: String,
}

/// The lowest and the highest quantizer. See [`Codec::quantizer`].
const BEST: u32 = 0;
const WORST: u32 = 51;

impl Default for Settings {
    fn default() -> Self {
        Self {
            codec: CodecChoice::default(),
            rate_control: RateControl::default(),
            // This shows a little loss.
            qp: 23,
            bitrate: 20_000,
            // Leaves room on a usual wireless network, also for the data that repairs.
            max_bitrate: 30_000,
            buffer: 100,
            min_qp: BEST,
            max_qp: WORST,
            preset: Preset::default(),
            // Each one is a picture of delay.
            b_frames: 0,
            // Nothing gets lost on the way.
            keyframe_interval: 0,
            profile: Profile::default(),
            coder: Coder::default(),
            references: 0,
            adaptive_quantization: Switch::default(),
            lookahead: 0,
            threads: 0,
            options: String::new(),
        }
    }
}

/// What a setting can be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Number {
        from: u32,
        to: u32,
    },
    /// The names, and what to call them for people.
    Choice(&'static [(&'static str, &'static str)]),
    Text,
}

/// What people need to know about one of the [`Settings`].
#[derive(Debug)]
pub struct Setting {
    pub name: &'static str,
    pub title: &'static str,
    pub help: &'static str,
    pub kind: Kind,
    /// The kinds of rate control that it counts for. None for all.
    only: &'static [RateControl],
    /// The newer codecs do not have it.
    is_h264: bool,
    /// Media Foundation has it, too.
    on_windows: bool,
}

const BITRATES: &[RateControl] = &[RateControl::Constant, RateControl::Variable];

const MAX_BITRATE_HELP: &str = if cfg!(windows) {
    "In kbit/s, for moments with much to show"
} else {
    "In kbit/s, for moments with much to show, such as a game. The CPU keeps to it only with \
     a variable bitrate"
};

/// Media Foundation takes no more than 2.
const MOST_B_FRAMES: u32 = if cfg!(windows) { 2 } else { 4 };

/// All of them, in the order in which they are shown. See [`settings`].
const SETTINGS: &[Setting] = &[
    Setting {
        name: "codec",
        title: "Codec",
        help: if cfg!(windows) {
            "HEVC and AV1 look better with the same bits, but need a graphics card on both \
             computers. Automatic takes H.264, which works everywhere, as do the others where \
             they cannot"
        } else {
            "HEVC and AV1 look better with the same bits, but need a GPU here. Automatic takes \
             them for clients that show them as smoothly as H.264. Without a GPU, and for \
             clients that cannot, it is H.264"
        },
        kind: Kind::Choice(&[
            ("automatic", "Automatic"),
            ("h264", "H.264"),
            ("hevc", "HEVC"),
            ("av1", "AV1"),
        ]),
        only: &[],
        is_h264: false,
        on_windows: false,
    },
    Setting {
        name: "rate-control",
        title: "Rate control",
        help: if cfg!(windows) {
            "Constant quality takes the bits that each picture needs. The others keep to a \
             bitrate, for a slow network"
        } else {
            "Constant quality takes the bits that each picture needs, but with a GPU no more \
             than the highest bitrate. The others keep to a bitrate, for a slow network"
        },
        kind: Kind::Choice(&[
            ("quality", "Constant quality"),
            ("constant", "Constant bitrate"),
            ("variable", "Variable bitrate"),
        ]),
        only: &[],
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "qp",
        title: "Quality (QP)",
        help: "From 1 to 51, for each codec. Lower looks better and takes more bits",
        kind: Kind::Number { from: 1, to: WORST },
        only: &[RateControl::Quality],
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "bitrate",
        title: "Bitrate",
        help: "In kbit/s, for each window",
        kind: Kind::Number {
            from: 100,
            to: 500_000,
        },
        only: BITRATES,
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "max-bitrate",
        title: "Highest bitrate",
        help: MAX_BITRATE_HELP,
        kind: Kind::Number {
            from: 100,
            to: 500_000,
        },
        only: if cfg!(windows) {
            &[RateControl::Variable]
        } else {
            &[RateControl::Quality, RateControl::Variable]
        },
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "buffer",
        title: "Rate buffer",
        help: "In milliseconds. How long a picture may go over the bitrate. Less is steadier, \
               and more looks better",
        kind: Kind::Number { from: 10, to: 5000 },
        only: BITRATES,
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "min-qp",
        title: "Best quality (lowest QP)",
        help: "From 0 to 51. Saves bits in what is easy to show",
        kind: Kind::Number {
            from: BEST,
            to: WORST,
        },
        only: BITRATES,
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "max-qp",
        title: "Worst quality (highest QP)",
        help: "From 0 to 51. Goes over the bitrate rather than look worse",
        kind: Kind::Number {
            from: BEST,
            to: WORST,
        },
        only: BITRATES,
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "preset",
        title: "Preset",
        help: "Slower looks better or takes fewer bits, but needs more of the GPU or CPU",
        kind: Kind::Choice(&[
            ("automatic", "Automatic"),
            ("slowest", "Slowest"),
            ("slower", "Slower"),
            ("slow", "Slow"),
            ("medium", "Medium"),
            ("fast", "Fast"),
            ("faster", "Faster"),
            ("fastest", "Fastest"),
        ]),
        only: &[],
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "b-frames",
        title: "B-frames",
        help: "Takes fewer bits. With NVENC nothing comes later, except with HEVC. \
               Others then show \
               everything later by at least as many pictures. Not every GPU has them. Only for \
               Roamer's own protocol",
        kind: Kind::Number {
            from: 0,
            to: MOST_B_FRAMES,
        },
        only: &[],
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "keyframe-interval",
        title: "Keyframe interval",
        help: "In pictures. 0 sends only one at the start, because nothing gets lost",
        kind: Kind::Number { from: 0, to: 3600 },
        only: &[],
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "profile",
        title: "Profile",
        help: "Only for H.264. Baseline has no B-frames and no CABAC, and takes the most bits",
        kind: Kind::Choice(&[
            ("automatic", "Automatic"),
            ("baseline", "Baseline"),
            ("main", "Main"),
            ("high", "High"),
        ]),
        only: &[],
        is_h264: true,
        on_windows: true,
    },
    Setting {
        name: "coder",
        title: "Entropy coder",
        help: "Only for H.264. CABAC takes fewer bits, and CAVLC less work",
        kind: Kind::Choice(&[
            ("automatic", "Automatic"),
            ("cabac", "CABAC"),
            ("cavlc", "CAVLC"),
        ]),
        only: &[],
        is_h264: true,
        on_windows: true,
    },
    Setting {
        name: "references",
        title: "Reference frames",
        help: "How many older pictures a new one can build on. 0 leaves it to the encoder",
        kind: Kind::Number { from: 0, to: 16 },
        only: &[],
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "adaptive-quantization",
        title: "Adaptive quantization",
        help: "Gives more bits to flat areas, where loss is easier to see. VAAPI has no such \
               setting, and x264 has it only with a bitrate",
        kind: Kind::Choice(&[("automatic", "Automatic"), ("off", "Off"), ("on", "On")]),
        only: &[],
        is_h264: false,
        on_windows: false,
    },
    Setting {
        name: "lookahead",
        title: "Lookahead",
        help: "In pictures. Spreads the bits better, but everything is seen that much later. \
               VAAPI has none. Only for Roamer's own protocol",
        kind: Kind::Number { from: 0, to: 32 },
        only: BITRATES,
        is_h264: false,
        on_windows: false,
    },
    Setting {
        name: "threads",
        title: "Threads",
        help: "For each window, if the CPU encodes. 0 leaves it to Roamer",
        kind: Kind::Number { from: 0, to: 16 },
        only: &[],
        is_h264: false,
        on_windows: true,
    },
    Setting {
        name: "options",
        title: "More options",
        help: "Any other option of the encoder in FFmpeg, as name=value with spaces in between. \
               List them with: ffmpeg -h encoder=h264_nvenc, hevc_vaapi or libx264. A codec \
               without such an option is not used",
        kind: Kind::Text,
        only: &[],
        is_h264: false,
        on_windows: false,
    },
];

/// From when on a change counts, for the owner.
pub const COUNTS: &str = if cfg!(windows) {
    "It counts from the next time that another computer connects."
} else {
    "It counts for apps that start from now on."
};

/// Those that the encoders of this system have.
pub fn settings() -> impl Iterator<Item = &'static Setting> {
    SETTINGS
        .iter()
        .filter(|it| it.on_windows || cfg!(not(windows)))
}

impl Setting {
    /// Whether it changes anything as long as the others are like this.
    #[must_use]
    pub fn counts(&self, settings: &Settings) -> bool {
        self.excluded_by(settings).is_none()
    }

    /// The option of the command because of which it changes nothing now.
    #[must_use]
    pub fn excluded_by(&self, settings: &Settings) -> Option<String> {
        let has_h264 = matches!(settings.codec, CodecChoice::Automatic | CodecChoice::H264);
        let name = if self.is_h264 && !has_h264 {
            "codec"
        } else if !self.only.is_empty() && !self.only.contains(&settings.rate_control) {
            "rate-control"
        } else {
            return None;
        };
        let setting = SETTINGS.iter().find(|it| it.name == name)?;
        Some(format!("--{name} {}", settings.get(setting)))
    }

    /// Says what is wrong with a value.
    fn read(&self, text: &str) -> Result<Value, String> {
        let text = text.trim();
        match self.kind {
            Kind::Number { from, to } => {
                let number = text.parse().ok().filter(|it| (from..=to).contains(it));
                let number: u32 =
                    number.ok_or_else(|| format!("it is a number from {from} to {to}"))?;
                Ok(number.into())
            }
            Kind::Choice(choices) => {
                let known = choices.iter().any(|(name, _)| *name == text);
                let names = || choices.iter().map(|(name, _)| *name).collect::<Vec<_>>();
                known
                    .then(|| text.into())
                    .ok_or_else(|| format!("it is one of: {}", names().join(", ")))
            }
            Kind::Text => match text.split_whitespace().find(|it| !is_option(it)) {
                Some(wrong) => Err(format!("\"{wrong}\" is not like name=value")),
                None => Ok(text.into()),
            },
        }
    }
}

fn is_option(text: &str) -> bool {
    let parts = text.split_once('=');
    parts.is_some_and(|(name, value)| !name.is_empty() && !value.is_empty())
}

impl Settings {
    /// The value of one of them as text.
    #[must_use]
    pub fn get(&self, setting: &Setting) -> String {
        match self.values().remove(setting.name) {
            Some(Value::String(text)) => text,
            Some(other) => other.to_string(),
            None => String::new(),
        }
    }

    /// Says what is wrong with the value, if anything is.
    pub fn set(&mut self, setting: &Setting, text: &str) -> Result<(), String> {
        let mut values = self.values();
        values.insert(setting.name.to_owned(), setting.read(text)?);
        *self = serde_json::from_value(values.into()).map_err(|error| error.to_string())?;
        Ok(())
    }

    fn values(&self) -> serde_json::Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(values)) => values,
            _ => unreachable!("these are fields with names"),
        }
    }

    /// For the program that encodes. It reads this with [`Self::from_argument`].
    #[must_use]
    pub fn to_argument(&self) -> String {
        Value::from(self.values()).to_string()
    }

    pub fn from_argument(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|error| error.to_string())
    }

    /// Without what this codec does not have.
    #[must_use]
    pub fn for_codec(&self, codec: Codec) -> Self {
        let mut it = self.clone();
        if codec != Codec::H264 {
            it.profile = Profile::default();
            it.coder = Coder::default();
        }
        it.sound()
    }

    /// With any codec.
    #[must_use]
    pub fn without_codec(&self) -> Self {
        Self {
            codec: CodecChoice::default(),
            ..self.clone()
        }
    }

    /// Without what cannot go together.
    #[must_use]
    pub fn sound(mut self) -> Self {
        if self.profile == Profile::Baseline {
            self.b_frames = 0;
            self.coder = Coder::Cavlc;
        }
        self.b_frames = self.b_frames.min(MOST_B_FRAMES);
        // The usual bitrate does not count for a constant quality.
        if self.rate_control == RateControl::Variable {
            self.max_bitrate = self.max_bitrate.max(self.bitrate);
        }
        self.max_qp = self.max_qp.max(self.min_qp);
        self
    }

    /// Without what holds pictures back.
    #[must_use]
    pub fn without_delay(&self) -> Self {
        Self {
            b_frames: 0,
            lookahead: 0,
            ..self.clone()
        }
    }

    /// The bitrate and the highest one, if there is one to keep to.
    #[must_use]
    pub fn bitrates(&self) -> Option<(u32, u32)> {
        match self.rate_control {
            RateControl::Quality => None,
            RateControl::Constant => Some((self.bitrate, self.bitrate)),
            RateControl::Variable => Some((self.bitrate, self.max_bitrate.max(self.bitrate))),
        }
    }

    /// The highest number of kbit that may wait, for a bitrate.
    #[must_use]
    pub fn buffer_for(&self, bitrate: u32) -> u32 {
        let size = u64::from(bitrate) * u64::from(self.buffer) / 1000;
        u32::try_from(size).unwrap_or(u32::MAX).max(1)
    }

    /// The limits of the quantizer that the owner has changed.
    #[must_use]
    pub fn limits(&self) -> (Option<u32>, Option<u32>) {
        let changed = |value: u32, usual: u32| (value != usual).then_some(value);
        (changed(self.min_qp, BEST), changed(self.max_qp, WORST))
    }
}

/// What an encoder has made and nobody has sent.
///
/// With B-frames it gives nothing for some pictures, and then several at once. The
/// client gets one with each new picture, so that they are shown one after the other.
#[derive(Debug, Default)]
pub struct Outbox {
    made: VecDeque<Vec<u8>>,
    /// How many pictures went in and have not come out.
    held: usize,
}

impl Outbox {
    /// A picture went in, and this came out. Returns what to send, which is nothing if
    /// the encoder waits for more.
    pub fn next(&mut self, made: impl IntoIterator<Item = Vec<u8>>) -> Vec<u8> {
        self.made.extend(made);
        self.held += 1;
        let Some(next) = self.made.pop_front() else {
            return Vec::new();
        };
        self.held -= 1;
        next
    }

    #[must_use]
    pub fn held(&self) -> usize {
        self.held
    }
}

/// The areas of the last pictures. The client gets the video of a picture later than the
/// picture has changed, so its areas have to come again.
#[derive(Debug)]
pub struct Changes<A>(VecDeque<Vec<A>>);

impl<A> Default for Changes<A> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<A: Clone + PartialEq> Changes<A> {
    /// Returns everything that may be new to the client with the next video. `held` is
    /// that of the [`Outbox`] before it gets the picture.
    pub fn with(&mut self, new: &[A], held: usize) -> Vec<A> {
        self.0.push_front(new.to_vec());
        self.0.truncate(held + 1);
        let mut all: Vec<A> = Vec::new();
        for area in self.0.iter().flatten() {
            if !all.contains(area) {
                all.push(area.clone());
            }
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(name: &str) -> &'static Setting {
        SETTINGS.iter().find(|it| it.name == name).unwrap()
    }

    fn with(changes: &[(&str, &str)]) -> Settings {
        let mut settings = Settings::default();
        for (name, value) in changes {
            settings.set(setting(name), value).unwrap();
        }
        settings
    }

    #[test]
    fn every_setting_is_described_and_takes_what_it_says() {
        let usual = Settings::default();
        let mut names: Vec<_> = SETTINGS.iter().map(|it| it.name).collect();
        names.sort_unstable();
        let fields = usual.values();
        assert!(names.iter().eq(fields.keys()), "{names:?} {fields:?}");
        for setting in SETTINGS {
            let values = match setting.kind {
                Kind::Number { from, to } => vec![from.to_string(), to.to_string()],
                Kind::Choice(choices) => choices.iter().map(|it| it.0.to_owned()).collect(),
                Kind::Text => vec!["psy=0 x264-params=me=umh:subme=7".to_owned(), String::new()],
            };
            for value in values.into_iter().chain([usual.get(setting)]) {
                let mut settings = usual.clone();
                settings.set(setting, &value).unwrap();
                assert_eq!(settings.get(setting), value, "{}", setting.name);
                let argument = settings.to_argument();
                assert_eq!(Settings::from_argument(&argument), Ok(settings));
            }
        }
    }

    #[test]
    fn a_wrong_value_changes_nothing_and_is_explained() {
        let mut settings = Settings::default();
        for (name, value, problem) in [
            ("qp", "0", "it is a number from 1 to 51"),
            ("bitrate", "20M", "it is a number from 100 to 500000"),
            ("coder", "fast", "it is one of: automatic, cabac, cavlc"),
            ("options", "psy=0 -bf", "\"-bf\" is not like name=value"),
        ] {
            assert_eq!(settings.set(setting(name), value), Err(problem.to_owned()));
        }
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn what_another_version_has_stored_is_still_understood() {
        assert_eq!(Settings::from_argument("{}"), Ok(Settings::default()));
        let some = Settings::from_argument(r#"{"b-frames": 2, "gone": 1}"#);
        assert_eq!(some, Ok(with(&[("b-frames", "2")])));
    }

    #[test]
    fn settings_that_cannot_go_together_are_made_to() {
        let baseline = with(&[("profile", "baseline"), ("b-frames", "2")]).sound();
        assert_eq!((baseline.b_frames, baseline.coder), (0, Coder::Cavlc));
        let low = with(&[("rate-control", "variable"), ("max-bitrate", "100")]).sound();
        assert_eq!(low.bitrates(), Some((20_000, 20_000)));
        assert_eq!(low.buffer_for(20_000), 2000);
        assert!(!setting("qp").counts(&low) && setting("bitrate").counts(&low));
        let quality = with(&[("max-bitrate", "100")]).sound();
        assert_eq!(quality.max_bitrate, 100, "below the usual bitrate");
    }

    #[test]
    fn each_codec_gets_only_what_it_has() {
        let settings = with(&[("profile", "baseline"), ("b-frames", "2"), ("qp", "30")]);
        for (codec, b_frames) in [(Codec::H264, 0), (Codec::Hevc, 2), (Codec::Av1, 2)] {
            let it = settings.for_codec(codec);
            let is_h264 = codec == Codec::H264;
            assert_eq!(it.profile == Profile::Baseline, is_h264, "{codec}");
            assert_eq!((it.b_frames, it.qp), (b_frames, 30), "{codec}");
        }
        for (choice, counts) in [("automatic", true), ("h264", true), ("av1", false)] {
            let settings = with(&[("codec", choice)]);
            let excluded_by = setting("coder").excluded_by(&settings);
            let expected = (!counts).then(|| format!("--codec {choice}"));
            assert_eq!(excluded_by, expected);
            assert!(setting("qp").counts(&settings));
        }
    }

    #[test]
    fn a_quantizer_means_the_same_for_each_codec() {
        assert_eq!(Codec::Hevc.quantizer(23, 63), 23);
        for (qp, expected) in [(0, 0), (1, 1), (23, 28), (51, 63)] {
            assert_eq!(Codec::Av1.quantizer(qp, 63), expected);
        }
    }

    #[test]
    fn pictures_that_come_together_go_one_by_one() {
        let mut outbox = Outbox::default();
        let mut changes = Changes::default();
        // As an encoder with two B-frames does it.
        let made = [&[0][..], &[], &[], &[3, 1, 2], &[], &[], &[6, 4, 5]];
        let mut sent = Vec::new();
        for (number, made) in made.iter().enumerate() {
            let areas = changes.with(&[number], outbox.held());
            let next = outbox.next(made.iter().map(|it| vec![*it]));
            sent.push((next.first().copied(), areas));
        }
        let pictures: Vec<_> = sent.iter().map(|it| it.0).collect();
        let expected = [Some(0), None, None, Some(3), Some(1), Some(2), Some(6)];
        assert_eq!(pictures, expected);
        // The decoder gives picture 1 with one of the last ones, at the earliest with 3.
        assert_eq!(sent[0].1, [0]);
        assert_eq!(sent[3].1, [3, 2, 1]);
        assert_eq!(outbox.held(), 2);
    }
}
