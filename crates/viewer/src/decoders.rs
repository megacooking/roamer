//! Which decoders work on this computer, and which of them a video gets.
//!
//! Only a test tells. A driver may offer a codec and then refuse a picture, or show it with
//! wrong colors. It may even crash, so another process does the test.

use std::{
    io::Read,
    process::{Command, Stdio},
    str::FromStr,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use roamer_protocol::{
    rate,
    stream::{Decodes, SMALLEST_FOR_GPU},
    video::Codec,
};
use tracing::{info, warn};

use crate::{
    desktop::Decoder,
    video::{Colors, Decode, Picture},
};

/// What decodes a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The graphics card.
    Gpu,
    Cpu,
}

impl Place {
    fn name(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
        }
    }
}

/// The user can choose with it: `gpu`, also for small videos, or `cpu`. Otherwise it is
/// what has worked best.
const CHOICE: &str = "ROAMER_DECODER";
/// Nobody has seen a graphics card decode on a real Windows yet. H.264 does well without
/// it there, so it stays with the CPU, and no other codec counts as smooth.
const IS_PROVEN: bool = cfg!(not(windows));
/// Longer than this for a picture in 1080p could make a game with 60 Hz stutter.
const SMOOTH: Duration = Duration::from_millis(8);
/// A driver that needs longer is stuck. A graphics card that sleeps takes a second.
const PATIENCE: Duration = Duration::from_secs(4);

/// `CREATE_NO_WINDOW`. Otherwise a console may show for a moment.
#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

const SIZE: (u16, u16) = (1920, 1088);
/// Two pictures of each codec, made by `samples/make.sh`.
const SAMPLES: [(Codec, [&[u8]; 2]); 3] = [
    (
        Codec::H264,
        [
            include_bytes!("samples/h264-1"),
            include_bytes!("samples/h264-2"),
        ],
    ),
    (
        Codec::Hevc,
        [
            include_bytes!("samples/hevc-1"),
            include_bytes!("samples/hevc-2"),
        ],
    ),
    (
        Codec::Av1,
        [
            include_bytes!("samples/av1-1"),
            include_bytes!("samples/av1-2"),
        ],
    ),
];
/// What is in them from the left to the right: red, green, blue and white, as brightness,
/// blue and red. The second one has them the other way around.
const BANDS: [[u8; 3]; 4] = [[54, 99, 254], [91, 79, 70], [18, 255, 116], [255, 128, 128]];

fn choice() -> Option<Place> {
    let choice = std::env::var(CHOICE).ok()?;
    let place = [Place::Gpu, Place::Cpu]
        .into_iter()
        .find(|it| it.name() == choice.trim());
    if place.is_none() {
        warn!("{CHOICE} is \"{choice}\", but only gpu and cpu count");
    }
    place
}

/// A decoder that has shown the samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tested {
    codec: Codec,
    place: Place,
    /// For one picture, until the CPU can read it.
    took: Duration,
}

/// Tests what may be used, and writes a line for each decoder that works.
pub fn test() {
    let choice = choice();
    for codec in Codec::ALL {
        let is_h264 = codec == Codec::H264;
        let may_use_gpu = match choice {
            Some(place) => place == Place::Gpu,
            None => IS_PROVEN || !is_h264,
        };
        let on_gpu = may_use_gpu
            .then(|| try_samples(codec, Place::Gpu))
            .flatten()
            // The CPU does H.264 well, so a slow card must not take it.
            .filter(|it| !is_h264 || choice.is_some() || it.took < SMOOTH);
        // Without H.264 on the CPU, nobody gets here.
        let found = on_gpu.or_else(|| {
            let on_cpu = (!is_h264).then(|| try_samples(codec, Place::Cpu));
            on_cpu.flatten()
        });
        if let Some(it) = found {
            println!("{it}");
        }
    }
}

impl std::fmt::Display for Tested {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (codec, place) = (self.codec.name(), self.place.name());
        write!(f, "{codec} {place} {} microseconds", self.took.as_micros())
    }
}

impl FromStr for Tested {
    type Err = ();

    fn from_str(line: &str) -> Result<Self, ()> {
        let mut words = line.split_whitespace();
        let (codec, place, took) = (words.next(), words.next(), words.next());
        let codecs = Codec::ALL.into_iter();
        let places = [Place::Gpu, Place::Cpu].into_iter();
        Ok(Self {
            codec: { codecs }.find(|it| Some(it.name()) == codec).ok_or(())?,
            place: { places }.find(|it| Some(it.name()) == place).ok_or(())?,
            took: Duration::from_micros(took.and_then(|it| it.parse().ok()).ok_or(())?),
        })
    }
}

/// Fails if a picture comes late or wrong.
fn try_samples(codec: Codec, place: Place) -> Option<Tested> {
    let (_, samples) = SAMPLES.iter().find(|it| it.0 == codec)?;
    let mut decoder = Decoder::new(codec, place, SIZE)?;
    let mut times = Vec::new();
    for round in 0..4 {
        let began = Instant::now();
        let picture = decoder.decode(samples[round % 2]).ok()??;
        // The first ones may wake it up.
        if round > 1 {
            times.push(began.elapsed());
        }
        if !shows_sample(&picture, round % 2 == 1) {
            info!(%codec, ?place, "a decoder shows wrong colors");
            return None;
        }
    }
    Some(Tested {
        codec,
        place,
        took: times.into_iter().min()?,
    })
}

fn shows_sample(picture: &Picture<'_>, is_turned: bool) -> bool {
    let near = |is: Option<&u8>, should: u8| is.is_some_and(|is| is.abs_diff(should) < 6);
    let (width, height) = (usize::from(SIZE.0), usize::from(SIZE.1));
    let is_right = |(band, colors): (usize, &[u8; 3])| {
        let band = if is_turned { 3 - band } else { band };
        // In the middle, and close to each corner.
        [(240, 544), (20, 20), (460, 20), (20, 1068), (460, 1068)]
            .iter()
            .all(|(x, y)| {
                let (x, y) = (band * width / 4 + x, *y);
                let (luma, stride) = picture.brightness;
                let [blue, red] = match picture.colors {
                    Colors::Apart((blue, blue_stride), (red, red_stride)) => [
                        blue.get(y / 2 * blue_stride + x / 2),
                        red.get(y / 2 * red_stride + x / 2),
                    ],
                    Colors::Mixed((both, stride)) => {
                        let at = y / 2 * stride + x / 2 * 2;
                        [both.get(at), both.get(at + 1)]
                    }
                };
                near(luma.get(y * stride + x), colors[0])
                    && near(blue, colors[1])
                    && near(red, colors[2])
            })
    };
    picture.size.0 >= width && picture.size.1 >= height && BANDS.iter().enumerate().all(is_right)
}

/// What the test has found.
#[derive(Debug, Default)]
pub struct Decoders {
    choice: Option<Place>,
    tested: Vec<Tested>,
}

/// Waits for the test, which the first call begins.
pub fn decoders() -> &'static Decoders {
    static FOUND: OnceLock<Decoders> = OnceLock::new();
    FOUND.get_or_init(|| {
        let tested = ask().unwrap_or_else(|error| {
            warn!(%error, "could not test the decoders, so there is only H.264");
            String::new()
        });
        info!(decoders = tested.trim().replace('\n', ", "), "tested");
        Decoders {
            choice: choice(),
            tested: tested.lines().filter_map(|it| it.parse().ok()).collect(),
        }
    })
}

fn ask() -> std::io::Result<String> {
    let mut command = Command::new(std::env::current_exe()?);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, NO_WINDOW);
    let mut child = command
        .arg("decoders")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let output = child.stdout.take();
    let read = thread::spawn(move || {
        let mut text = String::new();
        let _ = output.map(|mut it| it.read_to_string(&mut text));
        text
    });
    let end = Instant::now() + PATIENCE;
    while child.try_wait()?.is_none() {
        if Instant::now() > end {
            warn!("a decoder is stuck");
            child.kill()?;
            child.wait()?;
        }
        thread::sleep(Duration::from_millis(1));
    }
    // What it has said before a crash still counts.
    Ok(read.join().unwrap_or_default())
}

impl Decoders {
    /// For the host, which sends only what is in here, or H.264.
    ///
    /// The faster the screen is, the less time there is for a picture.
    pub fn told(&self, refresh: u32) -> Vec<Decodes> {
        let smooth = SMOOTH * rate::USUAL / refresh.max(rate::USUAL);
        let told = |it: &Tested| {
            let on_gpu = it.place == Place::Gpu;
            Decodes {
                codec: it.codec,
                on_gpu,
                is_smooth: IS_PROVEN && on_gpu && it.took < smooth,
            }
        };
        self.tested.iter().map(told).collect()
    }

    /// Where to decode such a video, best first.
    pub fn places(&self, codec: Codec, (width, height): (u16, u16)) -> &'static [Place] {
        let works = |it: &Tested| (it.codec, it.place) == (codec, Place::Gpu);
        let is_large = i32::from(width) * i32::from(height) >= SMALLEST_FOR_GPU;
        if self.tested.iter().any(works) && (is_large || self.choice == Some(Place::Gpu)) {
            &[Place::Gpu, Place::Cpu]
        } else {
            &[Place::Cpu]
        }
    }
}

/// Opens a decoder for a video of this size.
pub fn open(codec: Codec, place: Place, size: (u16, u16)) -> Option<Box<dyn Decode>> {
    Some(Box::new(Decoder::new(codec, place, size)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Brightness, blue and red of a picture without what is beyond its rows.
    fn planes(picture: &Picture<'_>) -> [Vec<u8>; 3] {
        let (width, height) = (usize::from(SIZE.0), usize::from(SIZE.1));
        let rows = |(plane, stride): (&[u8], usize), width: usize, height: usize| {
            let rows = plane.chunks(stride).take(height);
            rows.flat_map(|row| &row[..width]).copied().collect()
        };
        let brightness = rows(picture.brightness, width, height);
        let [blue, red] = match picture.colors {
            Colors::Apart(blue, red) => [blue, red].map(|it| rows(it, width / 2, height / 2)),
            Colors::Mixed(both) => {
                let both: Vec<u8> = rows(both, width, height / 2);
                [0, 1].map(|at| both.iter().skip(at).step_by(2).copied().collect())
            }
        };
        [brightness, blue, red]
    }

    #[test]
    fn a_graphics_card_shows_exactly_what_the_cpu_does() {
        for (codec, samples) in SAMPLES {
            let [mut on_cpu, mut on_gpu] = [Place::Cpu, Place::Gpu].map(|place| {
                let works = try_samples(codec, place);
                match works {
                    Some(it) => println!("{it}"),
                    None => println!("SKIPPED: {codec}, {place:?} does not work here"),
                }
                works.and_then(|_| Decoder::new(codec, place, SIZE))
            });
            // Not every Wine has it.
            let may_lack = cfg!(windows) || codec != Codec::H264;
            assert!(may_lack || on_cpu.is_some(), "every viewer needs it");
            let both = on_cpu.as_mut().zip(on_gpu.as_mut());
            if let Some((on_cpu, on_gpu)) = both {
                for sample in samples {
                    // Each comes out at once.
                    let expected = planes(&on_cpu.decode(sample).unwrap().unwrap());
                    let shown = planes(&on_gpu.decode(sample).unwrap().unwrap());
                    assert!(shown == expected, "{codec}");
                }
            }
        }
    }

    #[test]
    fn what_is_no_video_breaks_or_shows_nothing() {
        let mut decoder = Decoder::new(Codec::H264, Place::Cpu, SIZE).unwrap();
        assert!(!matches!(decoder.decode(b"no video"), Ok(Some(_))));
    }

    #[test]
    fn the_result_of_the_test_is_understood() {
        let tested = Tested {
            codec: Codec::Hevc,
            place: Place::Gpu,
            took: Duration::from_micros(2500),
        };
        assert_eq!(tested.to_string().parse(), Ok(tested));
        assert_eq!("hevc".parse::<Tested>(), Err(()));
        let decoders = |choice| Decoders {
            choice,
            tested: vec![tested],
        };
        let automatic = decoders(None);
        let both = [Place::Gpu, Place::Cpu];
        assert_eq!(automatic.places(Codec::Hevc, (1920, 1088)), both);
        assert_eq!(automatic.places(Codec::Hevc, (256, 192)), [Place::Cpu]);
        assert_eq!(automatic.places(Codec::H264, (1920, 1088)), [Place::Cpu]);
        let always = decoders(Some(Place::Gpu));
        assert_eq!(always.places(Codec::Hevc, (256, 192)), both);
        let told = automatic.told(120_000);
        assert_eq!((told.len(), told[0].is_smooth), (1, IS_PROVEN));
        let told = automatic.told(240_000);
        assert_eq!((told.len(), told[0].is_smooth), (1, false), "too slow");
    }
}
