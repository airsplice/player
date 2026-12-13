//! Decodes a stream's sections on several decoders at once.
//!
//! A section runs from one access unit that needs nothing before it (an
//! H.264 IDR picture) to the next, so each can go to a decoder of its own,
//! on a core of its own. The decoders are the ordinary single-threaded
//! ones and the frames come out in the same order with the same contents
//! as from one of them; they are only decoded earlier, and wait here until
//! asked for.
//!
//! The waiting frames cost memory, so they are held to a budget, and only
//! while reading ahead is switched on (the player on screen). The budget
//! starts small, which is enough to get past the slow frames of a stream
//! that decodes in time on average, and grows once frames have come out
//! late: a stream decoding slower than it plays needs the next section
//! well under way before the one on screen ends.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use anyhow::{Result, anyhow};

use super::{DecodedFrame, Picture, ReadAhead, VideoDecoder};

/// Access units taken in ahead of the frames given out, at most: enough to
/// reach the sections after the one being shown.
const MOST_PACKETS_AHEAD: usize = 1024;
/// The same bound in bytes of compressed video.
const MOST_BYTES_AHEAD: usize = 64 << 20;
/// Frames returned by one call: more than the one access unit that goes
/// in, so frames held here can drain. A caller that only called `decode`
/// would then give half as much as it took, and the decoders would run
/// out of sections to work ahead on; it gives the rest through `feed`.
const MOST_FRAMES_OUT: usize = 2;
/// The most decoders worth running: one for the section on screen and one
/// for the next. A third would only work on frames the budget has no
/// room for yet.
const MOST_WORKERS: usize = 2;

/// Makes one more decoder for the stream.
pub type MakeDecoder = Box<dyn Fn() -> Result<Box<dyn VideoDecoder>>>;
/// Whether an access unit starts a section: it and everything after it in
/// decode order can be decoded and shown without anything before it.
pub type StartsSection = Box<dyn Fn(&[u8]) -> bool + Send>;

/// How many decoders to run on this machine, leaving a core for the rest
/// of playback. Fewer than two is not worth the memory.
pub fn workers() -> usize {
    thread::available_parallelism().map_or(1, |n| n.get()).saturating_sub(1).min(MOST_WORKERS)
}

/// How much smaller the budget is until frames have come out late.
const LEAN: usize = 8;
/// The share of the budget left free for the section being given out.
const STEPS: usize = 8;
/// Frames this late (seconds) are not worth finishing the section for when
/// the next one is already under way: the same lag at which a single
/// decoder skips to the next keyframe.
const SKIP_LAG: f64 = 0.5;

/// Decoded frames held ahead at most, in bytes: a share of the machine's
/// memory.
pub fn frame_budget() -> usize {
    const DEFAULT_MEMORY: u64 = 4 << 30;
    let total = total_memory().unwrap_or(DEFAULT_MEMORY);
    (total / 16).clamp(64 << 20, 512 << 20) as usize
}

#[cfg(target_os = "linux")]
fn total_memory() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kib: u64 = info.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kib * 1024)
}

#[cfg(target_os = "macos")]
fn total_memory() -> Option<u64> {
    let mut bytes = 0u64;
    let mut len = size_of::<u64>();
    // SAFETY: the name is NUL-terminated and `bytes` is the u64 it writes.
    let ok = unsafe { libc::sysctlbyname(c"hw.memsize".as_ptr(), (&raw mut bytes).cast(), &raw mut len, std::ptr::null_mut(), 0) };
    (ok == 0).then_some(bytes)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn total_memory() -> Option<u64> {
    None
}

fn size(picture: &Picture) -> usize {
    match picture {
        Picture::Bgra(bgra) => bgra.len(),
        Picture::Nv12 { y, cb_cr } => y.len() + cb_cr.len(),
        // Pictures lent by a hardware decoder are its memory, not ours.
        #[allow(unreachable_patterns)]
        _ => 0,
    }
}

/// What a decoder made of one access unit, in the order it made them.
enum Out {
    Frame(DecodedFrame),
    Failed(String),
}

struct Section {
    id: u64,
    /// Access units no decoder has taken yet.
    packets: VecDeque<(i64, Box<[u8]>)>,
    /// No more access units will be added.
    closed: bool,
    /// A decoder is working on it.
    taken: bool,
    /// Its decoder has returned everything.
    done: bool,
    out: VecDeque<Out>,
    /// Bytes of the frames in `out`.
    held: usize,
}

#[derive(Default)]
struct State {
    /// Oldest first; the front is the one frames are given out from.
    sections: VecDeque<Section>,
    next_id: u64,
    /// Counts resets: work started before one is dropped.
    epoch: u64,
    discard_before: i64,
    limit: Option<(u32, u32)>,
    read_ahead: bool,
    /// Frames have come out too late to show on time, at some point.
    behind: bool,
    /// The last frames given out were late: the front section leaves out
    /// what nothing else needs until they are on time again.
    late: bool,
    /// Access units and frames left out to catch up, not yet reported.
    dropped: usize,
    budget: usize,
    /// The size of the frame decoded last: what one more is taken to cost.
    frame_bytes: usize,
    stop: bool,
}

impl State {
    /// Access units and bytes waiting for a decoder.
    fn waiting(&self) -> (usize, usize) {
        self.sections.iter().flat_map(|s| &s.packets).fold((0, 0), |(n, bytes), (_, data)| (n + 1, bytes + data.len()))
    }

    /// Whether the caller has given as much ahead as is useful.
    fn full(&self) -> bool {
        let (packets, bytes) = self.waiting();
        if self.read_ahead { packets >= MOST_PACKETS_AHEAD || bytes >= MOST_BYTES_AHEAD } else { packets >= 1 }
    }

    /// Whether the decoder of the section at `position` may decode one
    /// more access unit: while the frames held, and the room the sections
    /// before it still want, are within the budget. Frames due sooner come
    /// first. The front section, given out as it is decoded, wants a step
    /// of room to get ahead in. A section still waiting its turn keeps
    /// every frame it decodes, so it wants room for all it has left:
    /// without that, a later section that decodes fast fills the budget
    /// while a slow one before it comes to its turn with nothing ready. A
    /// section may always hold one frame, or nothing would ever come out.
    fn may_decode(&self, position: usize) -> bool {
        let budget = match (self.read_ahead, self.behind) {
            (false, _) => 0,
            (true, false) => self.budget / LEAN,
            (true, true) => self.budget,
        };
        let wanted = |(at, section): (usize, &Section)| match (section.done, at) {
            (true, _) => 0,
            (false, 0) => budget / STEPS,
            (false, _) => section.packets.len().saturating_mul(self.frame_bytes),
        };
        let wanted = self.sections.iter().take(position).enumerate().map(wanted).fold(0, usize::saturating_add);
        let held: usize = self.sections.iter().map(|s| s.held).sum();
        self.sections[position].held == 0 || held.saturating_add(wanted) < budget
    }

    /// Frames ready at the front, in order: a few, or the error that comes
    /// before them.
    fn collect(&mut self) -> Result<Vec<DecodedFrame>> {
        let mut frames = Vec::new();
        while let Some(front) = self.sections.front_mut() {
            while frames.len() < MOST_FRAMES_OUT {
                match front.out.pop_front() {
                    Some(Out::Frame(frame)) => {
                        front.held -= size(&frame.picture);
                        frames.push(frame);
                    }
                    Some(Out::Failed(why)) if frames.is_empty() => return Err(anyhow!(why)),
                    Some(failed) => {
                        front.out.push_front(failed);
                        return Ok(frames);
                    }
                    None => break,
                }
            }
            if !(front.done && front.out.is_empty()) {
                break;
            }
            self.sections.pop_front();
        }
        Ok(frames)
    }
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait(state).unwrap()
    }
}

/// What a worker does next with its section.
enum Work {
    /// Decode this access unit; `true` to leave it out instead if no other
    /// frame needs it, because its section is running late.
    Decode(i64, Box<[u8]>, bool),
    /// The section is complete: return what the decoder still holds.
    Finish,
    /// The section is gone (a reset), or everything is stopping.
    Leave,
}

fn worker(mut decoder: Box<dyn VideoDecoder>, shared: Arc<Shared>) {
    let mut applied_limit = None;
    loop {
        // Take the oldest section nobody has.
        let (id, epoch, discard_before) = {
            let mut st = shared.lock();
            loop {
                if st.stop {
                    return;
                }
                let (epoch, discard_before) = (st.epoch, st.discard_before);
                if let Some(section) = st.sections.iter_mut().find(|s| !s.taken) {
                    section.taken = true;
                    break (section.id, epoch, discard_before);
                }
                st = shared.wait(st);
            }
        };
        let mut failed = decoder.reset(discard_before).err().map(|e| format!("{e:#}"));
        loop {
            let work = {
                let mut st = shared.lock();
                loop {
                    let position = st.sections.iter().position(|s| s.id == id).filter(|_| !st.stop && st.epoch == epoch);
                    let Some(position) = position else { break Work::Leave };
                    if let Some(why) = failed.take() {
                        // A decoder that will not start gives the section up.
                        let section = &mut st.sections[position];
                        section.packets.clear();
                        section.out.push_back(Out::Failed(why));
                        section.closed = true;
                    }
                    if st.limit != applied_limit {
                        applied_limit = st.limit;
                        decoder.set_output_limit(applied_limit);
                    }
                    if st.sections[position].packets.is_empty() {
                        if st.sections[position].closed {
                            break Work::Finish;
                        }
                    } else if st.may_decode(position) {
                        let (pts, data) = st.sections[position].packets.pop_front().expect("not empty");
                        // The caller may be waiting for room to give more.
                        shared.changed.notify_all();
                        break Work::Decode(pts, data, st.late && position == 0);
                    }
                    st = shared.wait(st);
                }
            };
            let (out, finished) = match work {
                Work::Leave => break,
                Work::Decode(_, data, true) if decoder.is_droppable(&data) => {
                    shared.lock().dropped += 1;
                    continue;
                }
                Work::Decode(pts, data, _) => (decoder.decode(&data, pts), false),
                Work::Finish => (decoder.flush(), true),
            };
            let mut st = shared.lock();
            let current = st.epoch == epoch;
            if let Some(frame) = out.as_ref().ok().and_then(|frames| frames.last()) {
                st.frame_bytes = size(&frame.picture);
            }
            let Some(section) = st.sections.iter_mut().find(|s| s.id == id).filter(|_| current) else { break };
            match out {
                Ok(frames) => {
                    for frame in frames {
                        section.held += size(&frame.picture);
                        section.out.push_back(Out::Frame(frame));
                    }
                }
                Err(e) => section.out.push_back(Out::Failed(format!("{e:#}"))),
            }
            section.done = finished;
            shared.changed.notify_all();
            if finished {
                drop(st);
                // Its reference pictures are no use to the next section:
                // free them now rather than when that turns up.
                let _ = decoder.reset(i64::MIN);
                break;
            }
        }
    }
}

/// A decoder that spreads a stream's sections over several decoders.
pub struct Sections {
    /// Answers questions about access units; never decodes.
    probe: Box<dyn VideoDecoder>,
    starts: StartsSection,
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

impl Sections {
    /// `workers` decoders from `make`, holding up to `budget` bytes of
    /// frames between them once reading ahead is switched on.
    pub fn new(make: MakeDecoder, starts: StartsSection, workers: usize, budget: usize) -> Result<Self> {
        let probe = make()?;
        let shared = Arc::new(Shared { state: Mutex::new(State { discard_before: i64::MIN, budget, ..Default::default() }), changed: Condvar::new() });
        let mut sections = Self { probe, starts, shared, workers: Vec::new() };
        for n in 0..workers.max(1) {
            let (decoder, shared) = (make()?, sections.shared.clone());
            let thread = thread::Builder::new().name(format!("video-section-{n}")).spawn(move || worker(decoder, shared))?;
            sections.workers.push(thread);
        }
        Ok(sections)
    }

    /// Take one more access unit, into the section it belongs to.
    fn add(&self, st: &mut State, data: &[u8], pts: i64) {
        // Whatever comes first after a reset starts a section: the caller
        // chose it as a place decoding can start.
        if st.sections.back().is_none_or(|s| s.closed) || (self.starts)(data) {
            if let Some(last) = st.sections.back_mut() {
                last.closed = true;
            }
            let id = st.next_id;
            st.next_id += 1;
            st.sections.push_back(Section { id, packets: VecDeque::new(), closed: false, taken: false, done: false, out: VecDeque::new(), held: 0 });
        }
        st.sections.back_mut().expect("just checked").packets.push_back((pts, data.into()));
        self.shared.changed.notify_all();
    }

    /// Frames from the end of the stream, a few at a time; none once
    /// every section has given all of its own.
    fn finish_some(&mut self) -> Vec<DecodedFrame> {
        let mut st = self.shared.lock();
        if let Some(last) = st.sections.back_mut() {
            last.closed = true;
        }
        self.shared.changed.notify_all();
        loop {
            match st.collect() {
                Ok(frames) if frames.is_empty() && !st.sections.is_empty() => st = self.shared.wait(st),
                Ok(frames) => {
                    self.shared.changed.notify_all();
                    return frames;
                }
                Err(e) => log::debug!("video decode error at the end of the stream: {e:#}"),
            }
        }
    }
}

impl VideoDecoder for Sections {
    fn name(&self) -> &'static str {
        self.probe.name()
    }

    fn decode(&mut self, data: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let mut st = self.shared.lock();
        self.add(&mut st, data, pts);
        // With nothing ready, wait only when no more can usefully be given.
        loop {
            match st.collect() {
                Ok(frames) if frames.is_empty() && st.full() => st = self.shared.wait(st),
                out => {
                    // Frames taken make room for decoding more.
                    self.shared.changed.notify_all();
                    return out;
                }
            }
        }
    }

    fn feed(&mut self, data: &[u8], pts: i64) -> bool {
        let mut st = self.shared.lock();
        if !st.read_ahead || st.full() {
            return false;
        }
        self.add(&mut st, data, pts);
        true
    }

    fn is_keyframe(&self, data: &[u8]) -> bool {
        self.probe.is_keyframe(data)
    }

    fn is_droppable(&self, data: &[u8]) -> bool {
        self.probe.is_droppable(data)
    }

    fn flush(&mut self) -> Result<Vec<DecodedFrame>> {
        let mut all = Vec::new();
        loop {
            let frames = self.finish_some();
            if frames.is_empty() {
                return Ok(all);
            }
            all.extend(frames);
        }
    }

    fn flush_some(&mut self) -> Result<Option<Vec<DecodedFrame>>> {
        let frames = self.finish_some();
        Ok((!frames.is_empty()).then_some(frames))
    }

    fn reset(&mut self, discard_before: i64) -> Result<()> {
        let mut st = self.shared.lock();
        st.epoch += 1;
        st.sections.clear();
        st.discard_before = discard_before;
        self.shared.changed.notify_all();
        Ok(())
    }

    fn set_output_limit(&mut self, limit: Option<(u32, u32)>) {
        self.shared.lock().limit = limit;
        self.shared.changed.notify_all();
    }

    fn set_lag(&mut self, secs: f64) {
        let mut st = self.shared.lock();
        st.late = secs > 0.0;
        if st.late && !st.behind {
            log::debug!("video came out late: holding up to {} MB of frames ahead", st.budget >> 20);
            st.behind = true;
        }
        // Too late to catch up by leaving frames out: go on from the next
        // section, if its decoder has it under way.
        if secs > SKIP_LAG && st.sections.get(1).is_some_and(|next| next.taken) {
            let front = st.sections.pop_front().expect("there are two");
            let left = front.packets.len() + front.out.len();
            log::debug!("video was behind: left out the rest of a section ({left} frames)");
            st.dropped += left;
        }
        self.shared.changed.notify_all();
    }

    fn take_dropped(&mut self) -> usize {
        std::mem::take(&mut self.shared.lock().dropped)
    }

    fn read_ahead(&self) -> Option<ReadAhead> {
        let shared = self.shared.clone();
        Some(Arc::new(move |on| {
            shared.lock().read_ahead = on;
            shared.changed.notify_all();
        }))
    }
}

impl Drop for Sections {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.changed.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// What the test decoders share: a gate that holds marked access units
    /// in `decode`, and what each reset was told.
    #[derive(Default)]
    struct Bench {
        held: Mutex<bool>,
        released: Condvar,
        resets: Mutex<Vec<i64>>,
    }

    /// One frame per access unit, a frame late, like a decoder that
    /// reorders: the last comes out at the flush. An access unit is
    /// `[starts a section, droppable, fails, waits at the gate]`.
    struct Fake {
        bench: Arc<Bench>,
        last: Option<i64>,
        frame_bytes: usize,
    }

    fn unit(start: bool, droppable: bool, fails: bool, gated: bool) -> [u8; 4] {
        [start as u8, droppable as u8, fails as u8, gated as u8]
    }

    impl Fake {
        fn frame(&self, pts: i64) -> DecodedFrame {
            DecodedFrame { pts, width: 1, height: 1, picture: Picture::Bgra(vec![pts as u8; self.frame_bytes]) }
        }
    }

    impl VideoDecoder for Fake {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn decode(&mut self, data: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
            if data[3] == 1 {
                let mut held = self.bench.held.lock().unwrap();
                while *held {
                    held = self.bench.released.wait(held).unwrap();
                }
            }
            if data[2] == 1 {
                anyhow::bail!("bad access unit {pts}");
            }
            Ok(self.last.replace(pts).map(|p| self.frame(p)).into_iter().collect())
        }

        fn is_keyframe(&self, data: &[u8]) -> bool {
            data[0] == 1
        }

        fn is_droppable(&self, data: &[u8]) -> bool {
            data[1] == 1
        }

        fn flush(&mut self) -> Result<Vec<DecodedFrame>> {
            Ok(self.last.take().map(|p| self.frame(p)).into_iter().collect())
        }

        fn reset(&mut self, discard_before: i64) -> Result<()> {
            self.bench.resets.lock().unwrap().push(discard_before);
            self.last = None;
            Ok(())
        }
    }

    fn sections(bench: &Arc<Bench>, workers: usize, budget: usize, frame_bytes: usize) -> Sections {
        let bench = bench.clone();
        let make = move || Ok(Box::new(Fake { bench: bench.clone(), last: None, frame_bytes }) as Box<dyn VideoDecoder>);
        Sections::new(Box::new(make), Box::new(|data| data[0] == 1), workers, budget).unwrap()
    }

    fn pts_of(frames: Vec<DecodedFrame>) -> Vec<i64> {
        frames.into_iter().map(|f| f.pts).collect()
    }

    /// Wait for the decoders to get somewhere, within a budget.
    fn until(sections: &Sections, what: &str, done: impl Fn(&State) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut st = sections.shared.lock();
        while !done(&st) {
            assert!(Instant::now() < deadline, "{what}: not within 5 s");
            st = sections.shared.changed.wait_timeout(st, Duration::from_millis(50)).unwrap().0;
        }
    }

    #[test]
    fn frames_come_out_in_the_order_fed_whatever_decodes_them() {
        for read_ahead in [false, true] {
            let bench = Arc::new(Bench::default());
            let mut s = sections(&bench, 3, 1 << 20, 16);
            s.read_ahead().unwrap()(read_ahead);
            let mut out = Vec::new();
            // Sections of 1, 7, 2 and 30 access units.
            for pts in 0..40i64 {
                let start = matches!(pts, 0 | 1 | 8 | 10);
                out.extend(pts_of(s.decode(&unit(start, false, false, false), pts).unwrap()));
            }
            out.extend(pts_of(s.flush().unwrap()));
            assert_eq!(out, (0..40).collect::<Vec<_>>(), "read ahead {read_ahead}");
            assert!(s.shared.lock().sections.is_empty());
        }
    }

    #[test]
    fn the_end_can_be_taken_a_few_frames_at_a_time() {
        let bench = Arc::new(Bench::default());
        let mut s = sections(&bench, 2, 1 << 20, 16);
        s.read_ahead().unwrap()(true);
        let mut out = Vec::new();
        for pts in 0..20i64 {
            out.extend(pts_of(s.decode(&unit(pts % 10 == 0, false, false, false), pts).unwrap()));
        }
        while let Some(frames) = s.flush_some().unwrap() {
            assert!((1..=MOST_FRAMES_OUT).contains(&frames.len()));
            out.extend(pts_of(frames));
        }
        assert_eq!(out, (0..20).collect::<Vec<_>>());
        assert!(s.flush().unwrap().is_empty(), "nothing is left for a flush");
    }

    #[test]
    fn an_error_comes_out_where_it_happened() {
        let bench = Arc::new(Bench::default());
        let mut s = sections(&bench, 2, 1 << 20, 16);
        s.read_ahead().unwrap()(true);
        let (mut out, mut errors) = (Vec::new(), Vec::new());
        let mut take = |r: Result<Vec<DecodedFrame>>| match r {
            Ok(frames) => out.extend(frames.into_iter().map(|f| f.pts)),
            Err(e) => errors.push((e.to_string(), out.len())),
        };
        for pts in 0..12i64 {
            take(s.decode(&unit(pts % 6 == 0, false, pts == 3, false), pts));
        }
        // Whatever the calls above had not yet seen.
        while !s.shared.lock().sections.is_empty() {
            match s.flush_some() {
                Ok(Some(frames)) => take(Ok(frames)),
                Ok(None) => break,
                Err(e) => take(Err(e)),
            }
        }
        drop(take);
        // The decoder holds a frame back, so 0 and 1 came out before the
        // failure at 3 was reached; 3 itself never does.
        assert_eq!(out, [0, 1, 2, 4, 5, 6, 7, 8, 9, 10, 11]);
        assert!(errors.len() <= 1, "{errors:?}");
        if let Some((why, before)) = errors.first() {
            assert_eq!((why.as_str(), *before), ("bad access unit 3", 2));
        }
    }

    #[test]
    fn a_reset_drops_what_was_given_and_starts_wherever_told() {
        let bench = Arc::new(Bench::default());
        let mut s = sections(&bench, 2, 1 << 20, 16);
        s.read_ahead().unwrap()(true);
        *bench.held.lock().unwrap() = true;
        // Held at the gate: nothing of this can have come out.
        for pts in 0..6i64 {
            assert!(s.decode(&unit(pts == 0, false, false, true), pts).unwrap().is_empty());
        }
        s.reset(100).unwrap();
        *bench.held.lock().unwrap() = false;
        bench.released.notify_all();
        let mut out = Vec::new();
        // Not marked as a section start: after a reset the first one is.
        for pts in 100..104i64 {
            out.extend(pts_of(s.decode(&unit(false, false, false, false), pts).unwrap()));
        }
        out.extend(pts_of(s.flush().unwrap()));
        assert_eq!(out, [100, 101, 102, 103]);
        assert!(bench.resets.lock().unwrap().contains(&100), "the decoders are told where to discard up to");
    }

    #[test]
    fn frames_are_held_only_within_the_budget() {
        // Sections by (bytes of frames held, access units left, done).
        let section = |(held, left, done): (usize, usize, bool)| Section {
            id: 0,
            packets: (0..left).map(|_| (0, Box::default())).collect(),
            closed: true,
            taken: true,
            done,
            out: VecDeque::new(),
            held,
        };
        let state = |read_ahead, behind, sections: &[(usize, usize, bool)]| State {
            sections: sections.iter().map(|s| section(*s)).collect(),
            read_ahead,
            behind,
            budget: 800,
            frame_bytes: 10,
            ..Default::default()
        };
        // Not reading ahead: one frame each, and no more.
        assert!(state(false, false, &[(0, 9, false), (0, 9, false)]).may_decode(0));
        assert!(!state(false, false, &[(10, 9, false), (0, 9, false)]).may_decode(0));
        assert!(state(false, true, &[(10, 9, false), (0, 9, false)]).may_decode(1));
        // Reading ahead, on time: an eighth of the budget, between them.
        assert!(state(true, false, &[(99, 9, false), (0, 9, false)]).may_decode(0));
        assert!(!state(true, false, &[(60, 9, false), (40, 9, false)]).may_decode(0));
        // Once behind: all of it. The next section stops a step short, so
        // the front one always has room,
        assert!(state(true, true, &[(300, 9, false), (499, 9, false)]).may_decode(0));
        assert!(!state(true, true, &[(300, 9, false), (500, 9, false)]).may_decode(0));
        assert!(state(true, true, &[(300, 9, false), (399, 9, false)]).may_decode(1));
        assert!(!state(true, true, &[(300, 9, false), (400, 9, false)]).may_decode(1));
        // and needs no step once the front one has nothing left to decode.
        assert!(state(true, true, &[(300, 0, true), (499, 9, false)]).may_decode(1));
        assert!(!state(true, true, &[(300, 0, true), (500, 9, false)]).may_decode(1));
    }

    #[test]
    fn a_later_section_leaves_room_for_all_an_earlier_one_has_left() {
        let section = |(held, left, done): (usize, usize, bool)| Section {
            id: 0,
            packets: (0..left).map(|_| (0, Box::default())).collect(),
            closed: true,
            taken: true,
            done,
            out: VecDeque::new(),
            held,
        };
        let state = |sections: &[(usize, usize, bool)]| State {
            sections: sections.iter().map(|s| section(*s)).collect(),
            read_ahead: true,
            behind: true,
            budget: 800,
            frame_bytes: 10,
            ..Default::default()
        };
        // The front is decoded and playing out. The second has 60 access
        // units left, 600 bytes of frames to come: with 200 held between
        // them, there is no room left over for the third,
        assert!(!state(&[(100, 0, true), (90, 60, false), (10, 9, false)]).may_decode(2));
        // while the second itself goes on.
        assert!(state(&[(100, 0, true), (90, 60, false), (10, 9, false)]).may_decode(1));
        // With 20 left there is: 200 held and 200 wanted, of 800.
        assert!(state(&[(100, 0, true), (90, 20, false), (10, 9, false)]).may_decode(2));
        // Nothing is kept for a section that has decoded everything.
        assert!(state(&[(100, 0, true), (600, 0, true), (99, 9, false)]).may_decode(2));
        assert!(!state(&[(100, 0, true), (600, 0, true), (100, 9, false)]).may_decode(2));
        // A section with nothing may always make one frame.
        assert!(state(&[(100, 0, true), (690, 60, false), (0, 9, false)]).may_decode(2));
    }

    #[test]
    fn nothing_is_decoded_ahead_until_reading_ahead_is_switched_on() {
        let bench = Arc::new(Bench::default());
        let mut s = sections(&bench, 2, 1 << 20, 16);
        let mut out = Vec::new();
        for pts in 0..30i64 {
            out.extend(pts_of(s.decode(&unit(pts % 5 == 0, false, false, false), pts).unwrap()));
            // A frame or two per decoder at most, of the thirty given.
            let st = s.shared.lock();
            let (waiting, frames) = (st.waiting().0, st.sections.iter().map(|s| s.out.len()).sum::<usize>());
            assert!(waiting <= 4 && frames <= 4, "at {pts}: {waiting} waiting, {frames} frames held");
        }
        out.extend(pts_of(s.flush().unwrap()));
        assert_eq!(out, (0..30).collect::<Vec<_>>());
    }

    #[test]
    fn packets_given_ahead_come_out_in_their_turn() {
        let bench = Arc::new(Bench::default());
        let mut s = sections(&bench, 2, 1 << 20, 16);
        // Not while reading ahead is off: the caller decodes it as usual.
        assert!(!s.feed(&unit(true, false, false, false), 0));
        s.read_ahead().unwrap()(true);
        // Three sections given ahead, then one frame asked for at a time.
        for pts in 0..30i64 {
            assert!(s.feed(&unit(pts % 10 == 0, false, false, false), pts), "at {pts}");
        }
        let mut out = Vec::new();
        for pts in 30..40i64 {
            out.extend(pts_of(s.decode(&unit(pts == 30, false, false, false), pts).unwrap()));
        }
        out.extend(pts_of(s.flush().unwrap()));
        assert_eq!(out, (0..40).collect::<Vec<_>>());
    }

    #[test]
    fn no_more_is_taken_ahead_than_is_useful() {
        let bench = Arc::new(Bench::default());
        *bench.held.lock().unwrap() = true;
        let mut s = sections(&bench, 1, 1 << 20, 16);
        s.read_ahead().unwrap()(true);
        // The one decoder is held at its first access unit, so everything
        // else given waits; that stops at the bound.
        let taken = (0..2 * MOST_PACKETS_AHEAD as i64).take_while(|pts| s.feed(&unit(*pts == 0, false, false, *pts == 0), *pts)).count();
        assert!((MOST_PACKETS_AHEAD..=MOST_PACKETS_AHEAD + 1).contains(&taken), "{taken}");
        *bench.held.lock().unwrap() = false;
        bench.released.notify_all();
    }

    #[test]
    fn running_late_leaves_out_frames_nothing_else_needs() {
        let bench = Arc::new(Bench::default());
        let mut s = sections(&bench, 2, 1 << 20, 16);
        s.read_ahead().unwrap()(true);
        s.set_lag(0.1);
        let mut out = Vec::new();
        for pts in 0..10i64 {
            out.extend(pts_of(s.decode(&unit(pts == 0, pts % 2 == 1, false, false), pts).unwrap()));
        }
        out.extend(pts_of(s.flush().unwrap()));
        assert_eq!(out, [0, 2, 4, 6, 8]);
        assert_eq!(s.take_dropped(), 5);
        assert_eq!(s.take_dropped(), 0, "counted once");
        // On time again: everything is decoded.
        s.set_lag(-0.1);
        let mut out = Vec::new();
        for pts in 10..14i64 {
            out.extend(pts_of(s.decode(&unit(pts == 10, true, false, false), pts).unwrap()));
        }
        out.extend(pts_of(s.flush().unwrap()));
        assert_eq!(out, [10, 11, 12, 13]);
    }

    #[test]
    fn far_behind_goes_on_from_the_next_section() {
        let bench = Arc::new(Bench::default());
        let mut s = sections(&bench, 2, 1 << 20, 16);
        s.read_ahead().unwrap()(true);
        *bench.held.lock().unwrap() = true;
        // The first section's decoder is stuck on its first access unit.
        for pts in 0..4i64 {
            assert!(s.decode(&unit(pts == 0, false, false, true), pts).unwrap().is_empty());
        }
        for pts in 4..8i64 {
            assert!(s.decode(&unit(pts == 4, false, false, true), pts).unwrap().is_empty());
        }
        until(&s, "both sections are taken", |st| st.sections.iter().all(|s| s.taken));
        s.set_lag(SKIP_LAG * 2.0);
        // Three access units of the first section were still waiting.
        assert_eq!(s.take_dropped(), 3);
        *bench.held.lock().unwrap() = false;
        bench.released.notify_all();
        assert_eq!(pts_of(s.flush().unwrap()), [4, 5, 6, 7]);
    }

    #[test]
    fn far_behind_with_nothing_else_under_way_carries_on() {
        let bench = Arc::new(Bench::default());
        let mut s = sections(&bench, 1, 1 << 20, 16);
        s.read_ahead().unwrap()(true);
        *bench.held.lock().unwrap() = true;
        for pts in 0..6i64 {
            assert!(s.decode(&unit(pts % 3 == 0, false, false, true), pts).unwrap().is_empty());
        }
        // Its one decoder is on the first section: the second has not
        // begun, and would be no quicker to reach than the rest of this.
        until(&s, "the first section is taken", |st| st.sections[0].taken);
        s.set_lag(SKIP_LAG * 2.0);
        assert_eq!(s.take_dropped(), 0);
        *bench.held.lock().unwrap() = false;
        bench.released.notify_all();
        assert_eq!(pts_of(s.flush().unwrap()), [0, 1, 2, 3, 4, 5]);
    }
}
