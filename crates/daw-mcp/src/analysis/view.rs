//! Pictures of rendered sound for models that read images but not audio.
//!
//! An `analysis_job` with `view:true` keeps a small level grid of each render,
//! never its samples. `view_audio` draws the grid as a PNG with bar lines.
//! The picture leaves the machine only while the host shares images.
use super::*;
use crate::tools::LiveHostBackend;
use base64::{Engine, engine::general_purpose::STANDARD};

/// Semitone-and-a-bit rows from [`LOW_HZ`] up, nine octaves.
const BANDS: usize = 180;
const PER_OCTAVE: f32 = 20.;
const LOW_HZ: f32 = 31.25;
const MAX_COLUMNS: usize = 16_384;
/// The long window separates bass notes, the short one places attacks. Each
/// covers the rows from its frequency up to the next.
const WINDOWS: [(usize, f32); 3] = [(LONG, LOW_HZ), (4096, 320.), (SHORT, 1280.)];
const LONG: usize = 8192;
const SHORT: usize = 2048;
/// Memory for one job's grids. A long song with many tracks keeps fewer.
pub(super) const JOB_BYTES: usize = 48 * 1024 * 1024;
pub const MAX_LANES: usize = 4;
/// Colour range below the loudest cell in the picture.
const SPAN_DB: f32 = 70.;
/// A packed zero represents any level at or below the grid’s resolution.
const GRID_FLOOR_DB: f32 = -110.;

/// Half-decibel steps from -110 dBFS, enough for a picture.
fn pack(db: f32) -> u8 {
    ((db - GRID_FLOOR_DB) * 2.).round().clamp(0., 255.) as u8
}
fn unpack(v: u8) -> f32 {
    f32::from(v) / 2. + GRID_FLOOR_DB
}
fn power_db(p: f32) -> f32 {
    10. * p.max(1e-12).log10()
}

/// Levels over time and pitch. A full-scale sine reads 0 dBFS in its row.
pub(super) struct Grid {
    rate: u32,
    hop: usize,
    /// Column-major, [`BANDS`] rows each, lowest pitch first.
    cells: Vec<u8>,
    mid: Vec<u8>,
    side: Vec<u8>,
}

/// One FFT size: which bins, in what share, feed each row.
struct Resolution {
    size: usize,
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    scale: f32,
    rows: Vec<(usize, Vec<(usize, f32)>)>,
}
impl Resolution {
    fn new(size: usize, rate: f32, rows: impl Iterator<Item = usize>) -> Self {
        let window: Vec<f32> = (0..size)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / size as f32).cos())
            .collect();
        let energy: f32 = window.iter().map(|w| w * w).sum();
        let bin = rate / size as f32;
        let rows = rows
            .filter_map(|row| {
                let hz = LOW_HZ * 2f32.powf((row as f32 + 0.5) / PER_OCTAVE);
                let half = 2f32.powf(0.5 / PER_OCTAVE);
                // Rows overlap by half and span two bins or more, so a tone
                // between two rows, or a sub, still reads at its real level.
                let width = ((hz * half - hz / half) * 1.5).max(bin * 2.);
                let (from, to) = (hz - width / 2., hz + width / 2.);
                let parts: Vec<_> = (1..size / 2)
                    .filter_map(|k| {
                        let (a, b) = ((k as f32 - 0.5) * bin, (k as f32 + 0.5) * bin);
                        let share = (b.min(to) - a.max(from)) / bin;
                        (share > 0.).then_some((k, share))
                    })
                    .collect();
                (!parts.is_empty()).then_some((row, parts))
            })
            .collect();
        Self {
            size,
            fft: FftPlanner::new().plan_fft_forward(size),
            window,
            scale: 1. / (size as f32 * energy),
            rows,
        }
    }

    fn measure(&self, audio: &DecodedAudio, center: usize, buf: &mut [Complex32], out: &mut [u8]) {
        let (l, r) = (audio.left_slice(), audio.right_slice());
        let n = l.len().min(r.len());
        let buf = &mut buf[..self.size];
        for (i, (z, w)) in buf.iter_mut().zip(&self.window).enumerate() {
            let at = (center + i).wrapping_sub(self.size / 2);
            *z = if at < n {
                Complex32::new(finite(l[at]) * w, finite(r[at]) * w)
            } else {
                Complex32::default()
            };
        }
        self.fft.process(buf);
        for (row, parts) in &self.rows {
            // Left in the real part and right in the imaginary one: the two
            // mirrored bins together hold both channels' energy.
            let sum: f32 = parts
                .iter()
                .map(|&(k, share)| share * (buf[k].norm_sqr() + buf[self.size - k].norm_sqr()))
                .sum();
            out[*row] = pack(power_db(sum * self.scale));
        }
    }
}
fn finite(x: f32) -> f32 {
    if x.is_finite() { x } else { 0. }
}

impl Grid {
    pub(super) fn measure(audio: &DecodedAudio, cancel: &AtomicBool) -> Result<Self, String> {
        let rate = audio.sample_rate;
        // Past this many frames the short window would skip sound between
        // columns: such a render keeps its first eleven minutes or so.
        let frames = audio.frame_count().min(MAX_COLUMNS * SHORT);
        if rate == 0 || frames == 0 {
            return Err("No rendered samples".into());
        }
        let hop = (rate as usize / 100)
            .max(1)
            .max(frames.div_ceil(MAX_COLUMNS));
        let nyquist = rate as f32 / 2.;
        let row = |hz: f32| ((hz / LOW_HZ).log2() * PER_OCTAVE).round() as usize;
        let top = ((((nyquist / LOW_HZ).log2() * PER_OCTAVE) - 1.).max(0.) as usize).min(BANDS);
        let sizes: Vec<_> = WINDOWS
            .iter()
            .enumerate()
            .map(|(i, &(size, from))| {
                let to = WINDOWS.get(i + 1).map_or(top, |next| row(next.1).min(top));
                Resolution::new(size, rate as f32, row(from).min(top)..to)
            })
            .collect();
        let columns = frames.div_ceil(hop);
        let mut grid = Self {
            rate,
            hop,
            cells: vec![0; columns * BANDS],
            mid: Vec::with_capacity(columns),
            side: Vec::with_capacity(columns),
        };
        let mut buf = vec![Complex32::default(); LONG];
        for (i, out) in grid.cells.chunks_mut(BANDS).enumerate() {
            if i % 256 == 0 && cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            let from = i * hop;
            let to = (from + hop).min(frames);
            let (mut mid, mut side) = (0., 0.);
            for (l, r) in audio.left_slice()[from..to]
                .iter()
                .zip(&audio.right_slice()[from..to])
            {
                let (l, r) = (finite(*l), finite(*r));
                mid += ((l + r) * 0.5).powi(2);
                side += ((l - r) * 0.5).powi(2);
            }
            let n = (to - from).max(1) as f32;
            grid.mid.push(pack(power_db(mid / n)));
            grid.side.push(pack(power_db(side / n)));
            for size in &sizes {
                size.measure(audio, from + hop / 2, &mut buf, out);
            }
        }
        Ok(grid)
    }

    pub(super) fn bytes(&self) -> usize {
        self.cells.len() + self.mid.len() + self.side.len()
    }

    /// The columns under a time span, at least one, or none past the end.
    fn columns(&self, from: f64, to: f64) -> std::ops::Range<usize> {
        let at = |s: f64| (s.max(0.) * f64::from(self.rate) / self.hop as f64) as usize;
        let start = at(from);
        start.min(self.mid.len())..at(to).max(start + 1).min(self.mid.len())
    }
}

/// What to draw, resolved against the job's own snapshot of the song.
pub struct Picture {
    lanes: Vec<(String, Arc<Grid>)>,
    /// Song seconds and the song second where the render began.
    span: (f64, f64),
    origin: f64,
    /// Seconds and one-based bar number, or `None` for a beat.
    lines: Vec<(f64, Option<u64>)>,
    markers: Vec<(f64, String)>,
    title: String,
    info: Value,
}

/// Check the request against a finished job. Reads nothing but the job.
pub fn picture(
    host: &mut impl LiveHostBackend,
    args: &Map<String, Value>,
) -> Result<Picture, String> {
    if host.session_access()["image_sharing"] != true {
        return Err("Image sharing is off. The musician can enable Share pictures of the sound in Co-Producer Setup. analysis_job results and analyze_performance need no sharing.".into());
    }
    let id = args
        .get("job_id")
        .and_then(Value::as_str)
        .ok_or("Supply job_id from an analysis_job started with view:true")?;
    let tracks = match args.get("tracks").and_then(Value::as_array) {
        Some(ids) => ids
            .iter()
            .map(|v| v.as_u64().ok_or("tracks takes numeric track IDs"))
            .collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    let master = args
        .get("master")
        .and_then(Value::as_bool)
        .unwrap_or(tracks.is_empty());
    let wanted: Vec<Option<u64>> = master
        .then_some(None)
        .into_iter()
        .chain(tracks.into_iter().map(Some))
        .collect();
    if wanted.is_empty() || wanted.len() > MAX_LANES {
        return Err(format!(
            "Choose 1 to {MAX_LANES} lanes, counting the Master"
        ));
    }
    let (project, bounds, grids) = jobs::grids(host, id)?;
    let mut lanes = Vec::new();
    let mut described = Vec::new();
    for track in wanted {
        let grid = grids.get(&track).cloned().ok_or_else(|| {
            let kept: Vec<_> = grids.keys().flatten().collect();
            match track {
                _ if grids.is_empty() => "This job kept no pictures. Start analysis_job with view:true.".to_owned(),
                Some(t) => format!("Track {t} was not kept in this job. Available track IDs: {kept:?}. For others start analysis_job with view:true and stem_track_ids."),
                None => "The Master was not kept in this job".to_owned(),
            }
        })?;
        let name = match track {
            None => "MASTER".to_owned(),
            Some(t) => {
                let name = project.track(t).map_or("", |t| t.name.as_str());
                format!("{t}: {name}")
            }
        };
        described.push(json!({"track_id":track,"source":if track.is_some() {"isolated track or bus, before the Master"} else {"Master"}}));
        lanes.push((name, grid));
    }
    let tempo = project.tempo_map();
    let meter = project.signature_map();
    let (job_start, job_end) = bounds;
    let first = meter.bar_index(job_start) + 1;
    let last = meter.bar_index(job_end.saturating_sub(1).max(job_start)) + 1;
    let number = |k: &str| args.get(k).and_then(Value::as_u64);
    let start_bar = number("start_bar").unwrap_or(first);
    let bars = number("bars").unwrap_or((last + 1).saturating_sub(start_bar));
    if start_bar < first || start_bar > last || bars == 0 {
        return Err(format!("This job covers bars {first} to {last}"));
    }
    let end_bar = start_bar.saturating_add(bars).min(last + 1);
    let from = meter.bar_tick(start_bar - 1).max(job_start);
    let to = meter.bar_tick(end_bar - 1).min(job_end);
    let sec = |t: u64| tempo.tick_to_seconds(t);
    let span = (sec(from), sec(to));
    let mut lines = Vec::new();
    for bar in start_bar..=end_bar {
        let tick = meter.bar_tick(bar - 1);
        if (from..=to).contains(&tick) {
            lines.push((sec(tick), Some(bar)));
        }
        if end_bar - start_bar <= 16 && bar < end_bar {
            let beat = meter.at(tick).ticks_per_beat().max(1);
            let next = meter.bar_tick(bar);
            let mut t = tick + beat;
            while t < next {
                if (from..to).contains(&t) {
                    lines.push((sec(t), None));
                }
                t += beat;
            }
        }
    }
    let mut markers: Vec<_> = project
        .markers
        .iter()
        .filter(|m| (from..to).contains(&m.tick))
        .map(|m| (sec(m.tick), m.name.clone()))
        .collect();
    markers.sort_by(|a, b| a.0.total_cmp(&b.0));
    let shown_to = end_bar - 1;
    Ok(Picture {
        lanes,
        span,
        origin: sec(job_start),
        lines,
        markers,
        title: format!("BARS {start_bar}-{shown_to}"),
        info: json!({
            "job_id":id,"lanes":described,"start_bar":start_bar,"bars":end_bar-start_bar,
            "range_ticks":[from,to],"job_bars":[first,last],
            "axes":"Time runs left to right with a solid line at each bar and, up to 16 bars, a faint line at each beat. Pitch rises on a log scale, Hz on the left and note names on the right.",
            "reading":"Brighter is louder. Lanes share one colour scale. A vertical streak is an attack, a horizontal line is a held pitch with its overtones above it. LEVEL under each lane is the mono sum in dBFS. WIDTH, with one lane only, is side minus mid in dB: higher is wider and the floor is mono.",
            "limits":"Low notes blur by up to 0.1 s because pitch needs a longer window there. Use bars to zoom in. A picture shows what is present, not whether it sounds good."
        }),
    })
}

const WIDTH: usize = 1500;
const LEFT: usize = 74;
const RIGHT: usize = 44;
const PLOT: usize = WIDTH - LEFT - RIGHT;
const STRIP: usize = 84;
/// Palette: 0..HEAT is the heat map, then ink.
const HEAT: u8 = 240;
const PAPER: u8 = 240;
const INK: u8 = 241;
const RULE: u8 = 242;
const FAINT: u8 = 243;
const BLUE: u8 = 244;
const GREEN: u8 = 245;
const WHITE: u8 = 246;

/// The measured peak is distinct from the display ceiling. Quiet passages
/// need a stable colour scale; clipping the scale must not invent a signal.
struct ColourScale {
    peak: Option<f32>,
    ceiling: f32,
    floor: f32,
}

impl Picture {
    #[must_use]
    pub fn describe(&self) -> Value {
        let mut info = self.info.clone();
        let scale = self.scale();
        // No cell rose above the grid floor. Avoid reporting the display
        // ceiling as a measured peak for a quiet passage or a digital rest.
        info["loudest_dbfs"] = json!(scale.peak);
        info["grid_floor_dbfs"] = json!(GRID_FLOOR_DB);
        info["colour_ceiling_dbfs"] = json!(scale.ceiling);
        info["colour_span_db"] = json!(scale.ceiling - scale.floor);
        info
    }

    fn cell_range(&self, grid: &Grid, x: usize) -> std::ops::Range<usize> {
        let at = |x: usize| {
            self.span.0 - self.origin + (self.span.1 - self.span.0) * x as f64 / PLOT as f64
        };
        grid.columns(at(x), at(x + 1))
    }

    /// The brightest shown level, so a quiet passage still uses the scale.
    fn scale(&self) -> ColourScale {
        let peak = self
            .lanes
            .iter()
            .flat_map(|(_, g)| {
                let from = self.cell_range(g, 0).start;
                let to = self.cell_range(g, PLOT - 1).end.max(from);
                g.cells[from * BANDS..to * BANDS].iter()
            })
            .max()
            .copied()
            .unwrap_or(0);
        let peak = (peak != 0).then(|| unpack(peak));
        let ceiling = peak.unwrap_or(-60.).max(-60.);
        ColourScale {
            peak,
            ceiling,
            floor: (ceiling - SPAN_DB).max(GRID_FLOOR_DB),
        }
    }

    fn x_at(&self, seconds: f64) -> usize {
        let share = (seconds - self.span.0) / (self.span.1 - self.span.0).max(1e-9);
        LEFT + ((share * PLOT as f64).round().max(0.) as usize).min(PLOT - 1)
    }

    /// Draw the picture as an 8-bit palette PNG.
    pub fn png(&self) -> Result<Vec<u8>, String> {
        let row = match self.lanes.len() {
            1 => 3,
            2 => 2,
            _ => 1,
        };
        let plot = BANDS * row;
        let strips = if self.lanes.len() == 1 { 2 } else { 1 };
        let lane_height = 26 + plot + strips * (STRIP + 6) + 8;
        let height = 44 + lane_height * self.lanes.len() + 24;
        let mut c = Canvas {
            height,
            px: vec![PAPER; WIDTH * height],
        };
        let scale = self.scale();
        c.text(LEFT, 4, &self.title, INK, PLOT / 2);
        let key = match scale.peak {
            Some(peak) => format!(
                "BRIGHTEST {peak:.1} DBFS, SCALE {:.0} TO {:.0}",
                scale.floor, scale.ceiling
            ),
            None => format!("NO SIGNAL ABOVE {GRID_FLOOR_DB:.0} DBFS"),
        };
        c.text(
            WIDTH - RIGHT - text_width(&key),
            4,
            &key,
            INK,
            text_width(&key),
        );
        for (i, (at, name)) in self.markers.iter().enumerate() {
            let x = self.x_at(*at);
            let end = self
                .markers
                .get(i + 1)
                .map_or(WIDTH - RIGHT, |n| self.x_at(n.0));
            c.text(x + 2, 24, name, INK, end.saturating_sub(x + 6));
        }
        let mut y = 44;
        for (name, grid) in &self.lanes {
            c.text(LEFT, y + 2, name, INK, PLOT);
            y += 20;
            self.heat(&mut c, y, row, grid, &scale);
            y += plot + 6;
            self.strip(&mut c, y, grid, ("LEVEL", BLUE, (-60., 0.)), &|i| {
                unpack(grid.mid[i])
            });
            c_labels(&mut c, y, "0", "-60");
            y += STRIP + 6;
            if strips == 2 {
                self.strip(&mut c, y, grid, ("WIDTH", GREEN, (-40., 10.)), &|i| {
                    // Two silent channels have no width to report.
                    if grid.mid[i].max(grid.side[i]) < pack(-80.) {
                        -40.
                    } else {
                        unpack(grid.side[i]) - unpack(grid.mid[i])
                    }
                });
                c_labels(&mut c, y, "+10", "-40");
                y += STRIP + 6;
            }
            y += 8;
        }
        self.bar_numbers(&mut c, height - 20);
        c.encode()
    }

    fn heat(&self, c: &mut Canvas, y: usize, row: usize, grid: &Grid, scale: &ColourScale) {
        let plot = BANDS * row;
        for x in 0..PLOT {
            let columns = self.cell_range(grid, x);
            for band in 0..BANDS {
                let level = columns
                    .clone()
                    .map(|i| grid.cells[i * BANDS + band])
                    .max()
                    .unwrap_or(0);
                let shade =
                    ((unpack(level) - scale.floor) / (scale.ceiling - scale.floor)).clamp(0., 1.);
                let ink = (shade * f32::from(HEAT - 1)) as u8;
                for k in 0..row {
                    c.set(LEFT + x, y + plot - 1 - band * row - k, ink);
                }
            }
        }
        for &(at, bar) in &self.lines {
            let x = self.x_at(at);
            for dy in 0..plot {
                if bar.is_some() {
                    if dy % 3 != 2 {
                        c.set(x, y + dy, WHITE);
                    }
                } else if dy % 6 < 2 {
                    c.set(x, y + dy, FAINT);
                }
            }
        }
        let at = |hz: f32| {
            let up = (hz / LOW_HZ).log2() * PER_OCTAVE * row as f32;
            (up >= 0. && up < plot as f32).then(|| y + plot - 1 - up as usize)
        };
        let sparse = row == 1;
        for (hz, label) in [
            (40., "40"),
            (80., "80"),
            (160., "160"),
            (320., "320"),
            (640., "640"),
            (1250., "1.25K"),
            (2500., "2.5K"),
            (5000., "5K"),
            (10000., "10K"),
        ]
        .into_iter()
        .enumerate()
        .filter_map(|(i, v)| (!sparse || i % 2 == 0).then_some(v))
        {
            if let Some(line) = at(hz) {
                c.tick(LEFT - 5, line);
                c.text(
                    LEFT - 8 - text_width(label),
                    line.saturating_sub(7),
                    label,
                    INK,
                    LEFT,
                );
            }
        }
        // Middle C is C4 here, as in the note tools.
        for octave in (1..=9).filter(|o| !sparse || o % 2 == 0) {
            if let Some(line) = at(261.625_58 * 2f32.powi(octave - 4)) {
                c.tick(WIDTH - RIGHT, line);
                c.text(
                    WIDTH - RIGHT + 8,
                    line.saturating_sub(7),
                    &format!("C{octave}"),
                    INK,
                    RIGHT,
                );
            }
        }
    }

    fn strip(
        &self,
        c: &mut Canvas,
        y: usize,
        grid: &Grid,
        (label, ink, range): (&str, u8, (f32, f32)),
        level: &dyn Fn(usize) -> f32,
    ) {
        for &(at, bar) in &self.lines {
            let x = self.x_at(at);
            for dy in (0..STRIP).step_by(if bar.is_some() { 1 } else { 4 }) {
                c.set(x, y + dy, RULE);
            }
        }
        for x in 0..=PLOT {
            c.set(LEFT + x, y, RULE);
            c.set(LEFT + x, y + STRIP - 1, RULE);
        }
        let to_y = |db: f32| {
            let share = ((db - range.0) / (range.1 - range.0)).clamp(0., 1.);
            y + 1 + ((1. - share) * (STRIP - 3) as f32) as usize
        };
        let mut last = None;
        for x in 0..PLOT {
            let levels = self.cell_range(grid, x).map(level);
            let Some((low, high)) = levels.fold(None, |a: Option<(f32, f32)>, v| {
                Some(a.map_or((v, v), |(l, h)| (l.min(v), h.max(v))))
            }) else {
                last = None;
                continue;
            };
            let (mut a, mut b) = (to_y(high), to_y(low));
            let next = b;
            if let Some(prev) = last {
                a = a.min(prev);
                b = b.max(prev);
            }
            for py in a..=b {
                c.set(LEFT + x, py, ink);
            }
            last = Some(next);
        }
        c.text(2, y + STRIP / 2 - 7, label, INK, LEFT - 6);
    }

    fn bar_numbers(&self, c: &mut Canvas, y: usize) {
        let mut free = 0;
        for &(at, bar) in &self.lines {
            let Some(bar) = bar else { continue };
            let label = bar.to_string();
            let x = self.x_at(at);
            // The closing line belongs to the bar after the picture.
            if at < self.span.1 && x >= free && x + text_width(&label) < WIDTH {
                c.text(x, y, &label, INK, RIGHT);
                free = x + text_width(&label) + 14;
            }
        }
    }
}

fn c_labels(c: &mut Canvas, y: usize, high: &str, low: &str) {
    c.text(WIDTH - RIGHT + 2, y, high, INK, RIGHT);
    c.text(WIDTH - RIGHT + 2, y + STRIP - 15, low, INK, RIGHT);
}

struct Canvas {
    height: usize,
    px: Vec<u8>,
}
impl Canvas {
    fn set(&mut self, x: usize, y: usize, ink: u8) {
        if x < WIDTH && y < self.height {
            self.px[y * WIDTH + x] = ink;
        }
    }
    fn tick(&mut self, x: usize, y: usize) {
        for i in 0..5 {
            self.set(x + i, y, INK);
        }
    }
    /// Draw as many whole letters as fit in `room` pixels.
    fn text(&mut self, x: usize, y: usize, text: &str, ink: u8, room: usize) {
        for (i, ch) in text.chars().take(room / 12).enumerate() {
            for (col, bits) in glyph(ch).iter().enumerate() {
                for row in 0..7 {
                    if bits >> row & 1 == 1 {
                        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                            self.set(x + i * 12 + col * 2 + dx, y + row * 2 + dy, ink);
                        }
                    }
                }
            }
        }
    }
    fn encode(&self) -> Result<Vec<u8>, String> {
        // Dark violet through orange to pale yellow: even steps in lightness.
        const STOPS: [[f32; 3]; 9] = [
            [0., 0., 4.],
            [28., 16., 68.],
            [79., 18., 123.],
            [129., 37., 129.],
            [181., 54., 122.],
            [229., 80., 100.],
            [251., 135., 97.],
            [254., 194., 135.],
            [252., 253., 191.],
        ];
        let mut palette = Vec::with_capacity(256 * 3);
        for i in 0..HEAT {
            let at = f32::from(i) / f32::from(HEAT - 1) * 8.;
            let k = (at as usize).min(7);
            let f = at - k as f32;
            palette.extend((0..3).map(|j| (STOPS[k][j] * (1. - f) + STOPS[k + 1][j] * f) as u8));
        }
        for ink in [
            [255, 255, 255],
            [20, 20, 20],
            [190, 190, 190],
            [150, 150, 170],
            [31, 100, 180],
            [20, 130, 60],
            [235, 235, 235],
        ] {
            palette.extend(ink);
        }
        let mut out = Vec::new();
        let mut png = png::Encoder::new(&mut out, WIDTH as u32, self.height as u32);
        png.set_color(png::ColorType::Indexed);
        png.set_depth(png::BitDepth::Eight);
        png.set_palette(palette);
        let mut writer = png.write_header().map_err(|e| e.to_string())?;
        writer
            .write_image_data(&self.px)
            .map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())?;
        Ok(out)
    }
}

fn text_width(text: &str) -> usize {
    text.chars().count() * 12
}

/// Five columns, lowest bit at the top. Capitals only; accents and other
/// scripts show as a box, and the text beside the picture has the track ID.
fn glyph(c: char) -> [u8; 5] {
    match c.to_ascii_uppercase() {
        ' ' => [0; 5],
        '0' => [0x3e, 0x51, 0x49, 0x45, 0x3e],
        '1' => [0x00, 0x42, 0x7f, 0x40, 0x00],
        '2' => [0x42, 0x61, 0x51, 0x49, 0x46],
        '3' => [0x21, 0x41, 0x45, 0x4b, 0x31],
        '4' => [0x18, 0x14, 0x12, 0x7f, 0x10],
        '5' => [0x27, 0x45, 0x45, 0x45, 0x39],
        '6' => [0x3c, 0x4a, 0x49, 0x49, 0x30],
        '7' => [0x01, 0x71, 0x09, 0x05, 0x03],
        '8' => [0x36, 0x49, 0x49, 0x49, 0x36],
        '9' => [0x06, 0x49, 0x49, 0x29, 0x1e],
        'A' => [0x7e, 0x11, 0x11, 0x11, 0x7e],
        'B' => [0x7f, 0x49, 0x49, 0x49, 0x36],
        'C' => [0x3e, 0x41, 0x41, 0x41, 0x22],
        'D' => [0x7f, 0x41, 0x41, 0x22, 0x1c],
        'E' => [0x7f, 0x49, 0x49, 0x49, 0x41],
        'F' => [0x7f, 0x09, 0x09, 0x09, 0x01],
        'G' => [0x3e, 0x41, 0x49, 0x49, 0x7a],
        'H' => [0x7f, 0x08, 0x08, 0x08, 0x7f],
        'I' => [0x00, 0x41, 0x7f, 0x41, 0x00],
        'J' => [0x20, 0x40, 0x41, 0x3f, 0x01],
        'K' => [0x7f, 0x08, 0x14, 0x22, 0x41],
        'L' => [0x7f, 0x40, 0x40, 0x40, 0x40],
        'M' => [0x7f, 0x02, 0x0c, 0x02, 0x7f],
        'N' => [0x7f, 0x04, 0x08, 0x10, 0x7f],
        'O' => [0x3e, 0x41, 0x41, 0x41, 0x3e],
        'P' => [0x7f, 0x09, 0x09, 0x09, 0x06],
        'Q' => [0x3e, 0x41, 0x51, 0x21, 0x5e],
        'R' => [0x7f, 0x09, 0x19, 0x29, 0x46],
        'S' => [0x46, 0x49, 0x49, 0x49, 0x31],
        'T' => [0x01, 0x01, 0x7f, 0x01, 0x01],
        'U' => [0x3f, 0x40, 0x40, 0x40, 0x3f],
        'V' => [0x1f, 0x20, 0x40, 0x20, 0x1f],
        'W' => [0x3f, 0x40, 0x38, 0x40, 0x3f],
        'X' => [0x63, 0x14, 0x08, 0x14, 0x63],
        'Y' => [0x07, 0x08, 0x70, 0x08, 0x07],
        'Z' => [0x61, 0x51, 0x49, 0x45, 0x43],
        '-' | '–' | '—' => [0x08; 5],
        '+' => [0x08, 0x08, 0x3e, 0x08, 0x08],
        '.' => [0x00, 0x60, 0x60, 0x00, 0x00],
        ',' => [0x00, 0x50, 0x30, 0x00, 0x00],
        ':' => [0x00, 0x36, 0x36, 0x00, 0x00],
        '/' => [0x20, 0x10, 0x08, 0x04, 0x02],
        '#' => [0x14, 0x7f, 0x14, 0x7f, 0x14],
        '&' => [0x36, 0x49, 0x55, 0x22, 0x50],
        '(' => [0x00, 0x1c, 0x22, 0x41, 0x00],
        ')' => [0x00, 0x41, 0x22, 0x1c, 0x00],
        '_' => [0x40; 5],
        '\'' | '’' => [0x00, 0x05, 0x03, 0x00, 0x00],
        _ => [0x7f, 0x41, 0x41, 0x41, 0x7f],
    }
}

/// An MCP image block. Call only after [`picture`] has checked permission.
pub fn image_block(picture: &Picture) -> Result<Value, String> {
    Ok(json!({"type":"image","mimeType":"image/png","data":STANDARD.encode(picture.png()?)}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{JsonRpcRequest, handle_request};
    use crate::tools::headless::HeadlessHost;

    const RATE: u32 = 48_000;
    fn grid(left: Vec<f32>, right: Vec<f32>) -> Grid {
        let audio = DecodedAudio::from_channels(RATE, left, right, vec![]);
        Grid::measure(&audio, &AtomicBool::new(false)).unwrap()
    }
    fn tone(hz: f32, gain: f32, on: impl Fn(usize) -> bool) -> Vec<f32> {
        (0..RATE as usize)
            .map(|i| {
                let s = (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin();
                if on(i) { gain * s } else { 0. }
            })
            .collect()
    }
    fn row(hz: f32) -> usize {
        ((hz / LOW_HZ).log2() * PER_OCTAVE) as usize
    }
    /// Loudest row and its level at a column.
    fn peak(g: &Grid, column: usize) -> (usize, f32) {
        let cells = &g.cells[column * BANDS..(column + 1) * BANDS];
        let at = (0..BANDS).max_by_key(|i| cells[*i]).unwrap();
        (at, unpack(cells[at]))
    }

    #[test]
    fn tones_land_on_their_pitch_and_level_from_sub_to_treble() {
        for hz in [43.65, 110., 300., 340., 1000., 7000.] {
            let x = tone(hz, 0.5, |_| true);
            let (at, db) = peak(&grid(x.clone(), x), 50);
            assert!(at.abs_diff(row(hz)) <= 2, "{hz} Hz drew row {at}");
            assert!((db + 6.).abs() < 1.6, "{hz} Hz read {db} dBFS");
        }
    }

    #[test]
    fn opposite_channels_stay_visible_and_read_as_wide() {
        let x = tone(500., 0.5, |_| true);
        let g = grid(x.clone(), x.iter().map(|v| -v).collect());
        assert!(peak(&g, 50).1 > -8.);
        assert!(unpack(g.mid[50]) < -100. && unpack(g.side[50]) > -10.);
        let mono = grid(x.clone(), x);
        assert!(unpack(mono.side[50]) < -100.);
    }

    #[test]
    fn a_rest_has_no_measured_peak_and_quiet_music_keeps_its_real_level() {
        fn picture_of(samples: Vec<f32>) -> Picture {
            Picture {
                lanes: vec![("Reed".into(), Arc::new(grid(samples.clone(), samples)))],
                span: (0., 1.),
                origin: 0.,
                lines: vec![],
                markers: vec![],
                title: "Bar 4".into(),
                info: json!({}),
            }
        }
        fn middle_pixel(p: &Picture, band: usize) -> u8 {
            let mut reader = png::Decoder::new(std::io::Cursor::new(p.png().unwrap()))
                .read_info()
                .unwrap();
            let mut bytes = vec![0; reader.output_buffer_size().unwrap()];
            reader.next_frame(&mut bytes).unwrap();
            let y = 64 + (BANDS - 1 - band) * 3;
            bytes[y * WIDTH + LEFT + PLOT / 2]
        }
        let rest = picture_of(vec![0.; RATE as usize]);
        assert!(rest.describe()["loudest_dbfs"].is_null());
        assert_eq!(middle_pixel(&rest, row(440.)), 0);
        let soft = picture_of(tone(440., 0.0001, |_| true));
        let peak = soft.describe()["loudest_dbfs"].as_f64().unwrap();
        assert!((peak + 80.).abs() < 2., "{peak} dBFS");
        assert!(middle_pixel(&soft, row(440.)) > 0);
        assert_eq!(middle_pixel(&soft, row(7000.)), 0);
    }

    #[test]
    fn attacks_and_gaps_keep_their_time() {
        let half = RATE as usize / 2;
        let x = tone(2000., 0.5, |i| i >= half);
        let g = grid(x.clone(), x);
        // Half a second in, within the 43 ms short window. The abrupt start
        // spills faintly into the longer windows below.
        assert!(peak(&g, 45).1 < -55., "{:?}", peak(&g, 45));
        assert!(peak(&g, 53).1 > -9., "{:?}", peak(&g, 53));
        assert_eq!(g.mid[49], 0);
        assert!(unpack(g.mid[50]) > -10.);
    }

    #[test]
    fn long_renders_stay_bounded_and_cancel() {
        let long = MAX_COLUMNS * 480 + 480 * 100;
        let audio = DecodedAudio::from_channels(RATE, vec![0.; long], vec![0.; long], vec![]);
        assert!(Grid::measure(&audio, &AtomicBool::new(true)).is_err());
        let hop = long.div_ceil(MAX_COLUMNS);
        assert!(hop > 480 && long.div_ceil(hop) <= MAX_COLUMNS);
        // Even a job of the largest pictures keeps the Master and many tracks.
        const { assert!(JOB_BYTES / (MAX_COLUMNS * (BANDS + 2)) >= 16) };
    }

    fn call(h: &mut HeadlessHost, name: &str, args: Value) -> Value {
        let req: JsonRpcRequest = serde_json::from_value(json!({"jsonrpc":"2.0","id":1,
            "method":"tools/call","params":{"name":name,"arguments":args}}))
        .unwrap();
        handle_request(h, req).unwrap().result.unwrap()
    }
    fn body(v: &Value) -> Value {
        serde_json::from_str(v["content"][0]["text"].as_str().unwrap()).unwrap()
    }
    fn job(h: &mut HeadlessHost, args: Value) -> Value {
        let id = body(&call(h, "analysis_job", args))["job_id"].clone();
        for _ in 0..6000 {
            let v = body(&call(
                h,
                "analysis_job",
                json!({"action":"status","job_id":id}),
            ));
            if v["status"] != "pending" {
                assert_eq!(v["status"], "complete", "{v}");
                return id;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timeout")
    }
    fn size(result: &Value) -> (u32, u32) {
        let block = &result["content"][1];
        assert_eq!(block["type"], "image", "{result}");
        assert_eq!(block["mimeType"], "image/png");
        let bytes = STANDARD.decode(block["data"].as_str().unwrap()).unwrap();
        assert!(bytes.len() < 2_000_000, "{} bytes", bytes.len());
        let reader = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .unwrap();
        (reader.info().width, reader.info().height)
    }

    #[test]
    fn pictures_need_the_switch_a_view_job_and_the_current_song() {
        let mut p = HeadlessHost::empty_project();
        let first = p.tracks[0].id;
        let second = p.add_track("Vapor – 808").unwrap();
        for (track, pitch) in [(first, 48), (second, 60)] {
            let clip = p.add_clip(track, "Part", 0, 4 * 3840).unwrap();
            p.add_note(track, clip, pitch, 100, 0, 3 * 3840).unwrap();
        }
        let marker = p.add_marker(0);
        p.rename_marker(marker, "Hook");
        let settings =
            json!({"action":"start","start_tick":3840,"end_tick":11520,"tail_secs":0,"view":true});
        let mut off = HeadlessHost::new(p.clone(), None, vec![]);
        let id = job(&mut off, settings.clone());
        let refused = call(&mut off, "view_audio", json!({"job_id":id}));
        assert_eq!(refused["isError"], true);
        assert_eq!(refused["content"].as_array().unwrap().len(), 1);

        let mut h = HeadlessHost::new(p, None, vec![]).with_image_sharing(true);
        let access = body(&call(&mut h, "get_overdaw_context", json!({})))["access"].clone();
        assert_eq!(
            (&access["image_sharing"], &access["audio_sharing"]),
            (&json!(true), &json!(false))
        );
        let id = job(&mut h, settings.clone());
        let whole = call(&mut h, "view_audio", json!({"job_id":id}));
        let info = body(&whole);
        assert_eq!(info["job_bars"], json!([2, 3]));
        assert_eq!(info["range_ticks"], json!([3840, 11520]));
        assert_eq!(size(&whole).0, WIDTH as u32);
        let lanes = call(
            &mut h,
            "view_audio",
            json!({"job_id":id,"tracks":[first,second],"master":true,"start_bar":3,"bars":9}),
        );
        assert_eq!(body(&lanes)["range_ticks"], json!([7680, 11520]));
        assert_eq!(body(&lanes)["lanes"].as_array().unwrap().len(), 3);
        // Within the pixel limit of current vision models.
        assert!(size(&lanes).1 <= 2000);
        for bad in [
            json!({"job_id":id,"start_bar":1}),
            json!({"job_id":id,"start_bar":4}),
            json!({"job_id":id,"tracks":[999]}),
            json!({"job_id":id,"tracks":[first,first,second,second],"master":true}),
            json!({"job_id":id,"master":false}),
            json!({"job_id":"nope"}),
            json!({}),
        ] {
            assert_eq!(
                call(&mut h, "view_audio", bad.clone())["isError"],
                true,
                "{bad}"
            );
        }
        // The same request again reuses the job and still has its pictures.
        let again = job(&mut h, settings.clone());
        size(&call(&mut h, "view_audio", json!({"job_id":again})));
        // A job that did not ask for pictures kept none, even from a cache.
        let mut plain = settings;
        plain.as_object_mut().unwrap().remove("view");
        let plain = job(&mut h, plain);
        let none = call(&mut h, "view_audio", json!({"job_id":plain}));
        assert!(
            none["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("view:true")
        );
        call(&mut h, "create_track", json!({"name":"Edit"}));
        assert_eq!(
            call(&mut h, "view_audio", json!({"job_id":id}))["isError"],
            true
        );
    }
}
