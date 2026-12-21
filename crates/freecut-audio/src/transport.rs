//! Bounded 48 kHz audio transport. Worker decodes/mixes; CPAL only consumes.
use crate::mixer::{BLOCK, Layer, MeterClock, MeterSnapshot, Mixer};
use freecut_core::audio::{AudioClipPlan, GainDb, RATE, Stereo};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

const RING: usize = 16 * BLOCK;
const VOICES: usize = 16;
const PREROLL: u64 = BLOCK as u64 * 3;
const SLEEP: Duration = Duration::from_millis(2);
const POS_MASK: u64 = (1 << 44) - 1;
fn clock(epoch: u64, pos: u64) -> u64 {
    (epoch << 44) | (pos.min(POS_MASK))
}

fn worker_loop(s: &Arc<Shared>) {
    let mut mixer = Mixer::default();
    while !s.closed.load(Acquire) {
        let scene = s.command.lock().ok().and_then(|mut c| c.take());
        if let Some(scene) = scene {
            run(s, scene, &mut mixer);
        } else {
            thread::sleep(SLEEP);
        }
    }
}
fn run(s: &Arc<Shared>, scene: Scene, mixer: &mut Mixer) {
    let Scene {
        epoch,
        first,
        end,
        mut sources,
        master,
    } = scene;
    sources.retain(|x| x.plan.end > first);
    sources.sort_by_key(|x| x.plan.first);
    let mut pending = sources.into_iter().peekable();
    let mut voices = Vec::with_capacity(VOICES);
    let mut meters = MeterClock::default();
    let mut out = [[0.0; 2]; BLOCK];
    let mut at = first;
    while s.valid(epoch) && at < end {
        voices.retain(|v: &Voice| v.source.plan.end > at);
        let ahead = if at <= first + PREROLL {
            PREROLL
        } else {
            u64::from(RATE) / 3
        };
        while pending.peek().is_some_and(|x| x.plan.first <= at + ahead) && voices.len() < VOICES {
            if let Some(src) = pending.next()
                && let Some(v) = Voice::open(s.clone(), epoch, src, at)
            {
                voices.push(v);
            }
        }
        while pending.peek().is_some_and(|x| x.plan.first <= at) && voices.len() == VOICES {
            pending.next();
            s.limited.store(true, Release);
        }
        let mut stop = (at + BLOCK as u64).min(end);
        if let Some(v) = pending.peek() {
            stop = stop.min(v.plan.first.max(at + 1));
        }
        let mut missing = false;
        for v in &mut voices {
            if v.source.plan.first > at {
                stop = stop.min(v.source.plan.first);
                continue;
            }
            stop = stop.min(v.source.plan.end);
            v.poll(at);
            if let Some(chunk) = &v.next {
                let c_end = chunk.first + chunk.pcm.len() as u64;
                stop = stop.min(if at < chunk.first { chunk.first } else { c_end });
            } else if !v.done {
                missing = true;
            }
        }
        if missing || s.room() == 0 {
            if s.room() == RING as u64 {
                s.waiting.store(true, Release);
            }
            thread::sleep(SLEEP);
            continue;
        }
        let length = (stop - at).min(s.room()) as usize;
        let layers: Vec<_> = voices
            .iter()
            .filter_map(|v| {
                v.next.as_ref().map(|c| Layer {
                    plan: &v.source.plan,
                    first: c.first,
                    pcm: &c.pcm,
                    meter: v.source.meter,
                })
            })
            .collect();
        let peak = mixer.render(at, &layers, master, &mut out[..length]);
        let measured = meters.observe(at, peak);
        if let Ok(mut m) = s.meter.lock()
            && s.valid(epoch)
        {
            if m.len() >= 128 {
                m.pop_front();
            }
            m.push_back((at, measured.clone()));
        }
        if !s.valid(epoch) {
            break;
        }
        s.push(epoch, &out[..length]);
        s.waiting.store(false, Release);
        at += length as u64;
    }
    if s.valid(epoch) {
        s.finished.store(epoch, Release);
    }
}

#[derive(Clone, PartialEq)]
pub struct SourceRequest {
    pub path: PathBuf,
    pub plan: AudioClipPlan,
    pub meter: usize,
}

struct Cell {
    l: AtomicU32,
    r: AtomicU32,
    epoch: AtomicU64,
}
struct Scene {
    epoch: u64,
    first: u64,
    end: u64,
    sources: Vec<SourceRequest>,
    master: GainDb,
}
struct Shared {
    ring: Vec<Cell>,
    put: AtomicU64,
    get: AtomicU64,
    epoch: AtomicU64,
    position: AtomicU64,
    end: AtomicU64,
    finished: AtomicU64,
    active: AtomicBool,
    waiting: AtomicBool,
    closed: AtomicBool,
    limited: AtomicBool,
    command: Mutex<Option<Scene>>,
    meter: Mutex<VecDeque<(u64, MeterSnapshot)>>,
    error: Mutex<Option<String>>,
}
impl Shared {
    fn valid(&self, e: u64) -> bool {
        !self.closed.load(Acquire) && self.active.load(Acquire) && self.epoch.load(Acquire) == e
    }
    fn advance(&self, e: u64, n: u64) {
        let old = self.position.load(Relaxed);
        if old >> 44 == clock(e, 0) >> 44 {
            let _ = self.position.compare_exchange(
                old,
                clock(e, ((old & POS_MASK) + n).min(self.end.load(Acquire))),
                Release,
                Relaxed,
            );
        }
    }
    fn report(&self, msg: String) {
        if let Ok(mut e) = self.error.lock() {
            *e = Some(msg);
        }
    }
    fn room(&self) -> u64 {
        (RING as u64).saturating_sub(
            self.put
                .load(Relaxed)
                .saturating_sub(self.get.load(Acquire)),
        )
    }
    fn push(&self, e: u64, data: &[Stereo]) {
        let i = self.put.load(Relaxed);
        for (k, p) in data.iter().enumerate() {
            let cell = &self.ring[((i + k as u64) % (RING as u64)) as usize];
            cell.l.store(p[0].to_bits(), Relaxed);
            cell.r.store(p[1].to_bits(), Relaxed);
            cell.epoch.store(e, Relaxed);
        }
        self.put.store(i + data.len() as u64, Release);
    }
    fn pop(&self, e: u64) -> Option<Stereo> {
        let mut i = self.get.load(Relaxed);
        let end = self.put.load(Acquire);
        while i < end {
            let c = &self.ring[(i % (RING as u64)) as usize];
            // Read data before freeing the slot for our sole producer.
            let found = c.epoch.load(Relaxed);
            let p = [
                f32::from_bits(c.l.load(Relaxed)),
                f32::from_bits(c.r.load(Relaxed)),
            ];
            i += 1;
            self.get.store(i, Release);
            if found == e {
                return Some(p);
            }
            if !self.valid(e) {
                break;
            }
        }
        None
    }
}

pub struct Transport {
    shared: Arc<Shared>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Paused,
    Buffering,
    Playing,
}

impl Transport {
    pub fn headless(rate: u32) -> (Self, Consumer) {
        let s = Arc::new(Shared {
            ring: (0..RING)
                .map(|_| Cell {
                    l: AtomicU32::new(0),
                    r: AtomicU32::new(0),
                    epoch: AtomicU64::new(0),
                })
                .collect(),
            put: AtomicU64::new(0),
            get: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            position: AtomicU64::new(0),
            end: AtomicU64::new(0),
            finished: AtomicU64::new(0),
            active: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            limited: AtomicBool::new(false),
            command: Mutex::new(None),
            meter: Mutex::new(VecDeque::new()),
            error: Mutex::new(None),
        });
        let worker = s.clone();
        thread::spawn(move || worker_loop(&worker));
        let player = Self { shared: s.clone() };
        let consumer = Consumer {
            shared: s,
            rate: rate.max(1),
            epoch: 0,
            phase: 0,
            a: None,
            b: None,
        };
        (player, consumer)
    }
    pub fn start(&self, first: u64, end: u64, sources: Vec<SourceRequest>, master: GainDb) {
        self.shared.active.store(false, Release);
        self.shared.waiting.store(true, Release);
        self.shared.limited.store(false, Release);
        let e = self.shared.epoch.fetch_add(1, Relaxed) + 1;
        self.shared.position.store(clock(e, first), Release);
        self.shared.end.store(end, Release);
        if let Ok(mut m) = self.shared.meter.lock() {
            m.clear();
        }
        if let Ok(mut c) = self.shared.command.lock() {
            *c = Some(Scene {
                epoch: e,
                first,
                end,
                sources,
                master,
            });
            self.shared.active.store(true, Release);
        }
    }
    pub fn pause(&self) {
        self.shared.active.store(false, Release);
        self.shared.epoch.fetch_add(1, Release);
        if let Ok(mut m) = self.shared.meter.lock() {
            m.clear();
        }
    }
    pub fn state(&self) -> State {
        if !self.shared.active.load(Acquire) {
            State::Paused
        } else if self.shared.waiting.load(Acquire) {
            State::Buffering
        } else {
            State::Playing
        }
    }
    pub fn cursor(&self) -> u64 {
        self.shared.position.load(Acquire) & POS_MASK
    }
    pub fn meters(&self) -> MeterSnapshot {
        let cursor = self.cursor();
        self.shared.meter.lock().map_or_else(
            |_| MeterSnapshot::default(),
            |m| {
                m.iter()
                    .rev()
                    .find(|(at, _)| *at <= cursor)
                    .map_or_else(MeterSnapshot::default, |(_, x)| x.clone())
            },
        )
    }
    pub fn limited(&self) -> bool {
        self.shared.limited.load(Acquire)
    }
    pub fn take_error(&self) -> Option<String> {
        self.shared.error.lock().ok()?.take()
    }
}
impl Drop for Transport {
    fn drop(&mut self) {
        self.shared.closed.store(true, Release);
    }
}

// Fractional integer phase for a non-48 kHz device. No callback allocation,
// mutex, decoder, process, or unbounded wait. Returning None means underrun.
pub struct Consumer {
    shared: Arc<Shared>,
    rate: u32,
    epoch: u64,
    phase: u64,
    a: Option<Stereo>,
    b: Option<Stereo>,
}
impl Consumer {
    pub fn read(&mut self) -> Option<Stereo> {
        let e = self.shared.epoch.load(Acquire);
        if !self.shared.valid(e)
            || self.shared.position.load(Acquire) & POS_MASK >= self.shared.end.load(Acquire)
        {
            return None;
        }
        if e != self.epoch {
            self.epoch = e;
            self.phase = 0;
            self.a = None;
            self.b = None;
        }
        if self.rate == RATE {
            let p = self.shared.pop(e)?;
            if !self.shared.valid(e) {
                return None;
            }
            self.shared.advance(e, 1);
            return Some(p);
        }
        let rate = u64::from(self.rate);
        if self.a.is_none() {
            self.a = self.shared.pop(e);
        }
        while self.phase >= rate {
            if self.b.is_none() {
                self.b = self.shared.pop(e);
            }
            self.a = Some(self.b.take()?);
            self.phase -= rate;
        }
        let a = self.a?;
        let p = if self.phase == 0 {
            a
        } else {
            if self.b.is_none() {
                self.b = self.shared.pop(e);
            }
            let b = match self.b {
                Some(b) => b,
                None if self.shared.finished.load(Acquire) == e => a,
                None => return None,
            };
            let t = self.phase as f32 / self.rate as f32;
            [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
        };
        if !self.shared.valid(e) {
            return None;
        }
        let prev = self.phase / rate;
        self.phase += u64::from(RATE);
        self.shared.advance(e, self.phase / rate - prev);
        Some(p)
    }
    pub fn fill_f32(&mut self, output: &mut [f32], channels: usize) {
        for frame in output.chunks_mut(channels.max(1)) {
            let [l, r] = self.read().unwrap_or_default();
            if frame.len() == 1 {
                frame[0] = (l + r) * 0.5;
            } else {
                frame[0] = l;
                frame[1] = r;
                frame[2..].fill(0.0);
            }
        }
    }
}

struct Chunk {
    first: u64,
    pcm: Vec<Stereo>,
}
struct Voice {
    source: SourceRequest,
    cancel: Arc<AtomicBool>,
    rx: mpsc::Receiver<Chunk>,
    next: Option<Chunk>,
    done: bool,
}
impl Drop for Voice {
    fn drop(&mut self) {
        self.cancel.store(true, Release);
    }
}
impl Voice {
    fn open(s: Arc<Shared>, e: u64, source: SourceRequest, position: u64) -> Option<Self> {
        let w = source.plan.window(position)?;
        let (tx, rx) = mpsc::sync_channel(8);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker = cancel.clone();
        let path = source.path.clone();
        thread::spawn(move || {
            let mut first = w.first;
            let r = freecut_media::audio::stream_pcm(&path, w, &worker, |pcm| {
                for (k, p) in pcm.chunks(BLOCK).enumerate() {
                    let mut data = Chunk {
                        first: first + k as u64 * BLOCK as u64,
                        pcm: p.to_vec(),
                    };
                    loop {
                        if worker.load(Acquire) || !s.valid(e) {
                            return false;
                        }
                        match tx.try_send(data) {
                            Ok(()) => break,
                            Err(mpsc::TrySendError::Full(x)) => {
                                data = x;
                                thread::sleep(SLEEP);
                            }
                            Err(mpsc::TrySendError::Disconnected(_)) => return false,
                        }
                    }
                }
                first += pcm.len() as u64;
                true
            });
            if let Err(err) = r
                && s.valid(e)
                && !worker.load(Acquire)
            {
                s.report(err.to_string());
            }
        });
        Some(Self {
            source,
            cancel,
            rx,
            next: None,
            done: false,
        })
    }
    fn poll(&mut self, at: u64) {
        while self
            .next
            .as_ref()
            .is_none_or(|c| c.first + c.pcm.len() as u64 <= at)
            && !self.done
        {
            self.next = None;
            match self.rx.try_recv() {
                Ok(c) => self.next = Some(c),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => self.done = true,
            }
        }
    }
}
