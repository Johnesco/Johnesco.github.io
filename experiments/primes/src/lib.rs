use wasm_bindgen::prelude::*;

const GRID_SIZE: u32 = 120; // cells per side: gaps up to 2 * 120 - 2 = 238
const GRID_CELLS: usize = (GRID_SIZE * GRID_SIZE) as usize;
const INITIAL_SIEVE_LIMIT: u32 = 100_000;

// ─── Segmented sieve layout ─────────────────────────────────────
// One bit per odd number: bit i of a segment stands for low + 2i + 1, and a set
// bit means "still possibly prime". 64 KB of bits stays in the CPU cache.
const SEG_BYTES: usize = 1 << 16;
const SEG_BITS: u32 = (SEG_BYTES * 8) as u32; // 524,288 odd numbers
const SEG_SPAN: u64 = SEG_BITS as u64 * 2; // 1,048,576 integers per segment
// Multiples of 3, 5, 7, 11 and 13 form a pattern that repeats every 15015 odd
// numbers, so every 15015 bytes. It is built once and copied into each segment.
const WHEEL_BYTES: usize = 3 * 5 * 7 * 11 * 13;
const FIRST_BASE: usize = 6; // base[6] = 17, the first prime the wheel leaves to do
// Sieving primes are kept below 2^24, which is enough to sieve up to its square.
const BASE_LIMIT: u64 = 1 << 24;
const SIEVE_END: u64 = 1 << 48;

// ─── What is kept ───────────────────────────────────────────────
// The run has two parts.
//
// Below HISTORY_END every prime is kept, as one byte: half the gap to the prime
// after it. (Every gap but the first is even, and none below 2^32 is wider than
// 336.) Any mode can read that history back, from the first prime, at any time.
//
// Beyond it nothing is kept: there are far too many primes. Gaps are counted
// into running totals (and the views' statistics, see S_*) as they are found and
// then dropped; the views draw from those, so they all carry on past the history.
const HISTORY_END: u64 = 1 << 32;
const CHUNK_BITS: usize = 20; // history gaps are kept in 1 MB chunks, so growing never copies
const CHUNK: usize = 1 << CHUNK_BITS;
const CHUNK_MASK: usize = CHUNK - 1;
const MARK_BITS: usize = 10; // every 1024th prime's value is kept as a mark
const MARK_MASK: usize = (1 << MARK_BITS) - 1;
const WINDOW_MAX: usize = 1 << 18; // most primes decoded by one fill_window call

const SIZE_SLOTS: usize = 1024; // per-size totals, indexed by half the gap; no gap in range is near 2048
const RECENT: usize = 4096; // the newest gaps of each tick are kept, for views that draw them
const STATE_VERSION: f64 = 2.0;
const STATE_HEAD: usize = 12; // numbers before the lists in export_state()

// ─── Statistics for the views ───────────────────────────────────
// Every gap of the run is counted into these as it is found, so a view can open
// at the front of the run and keep going past the history, and a replay engine
// can show the same views from the start. They live in one block of numbers
// (`stats`), at the S_* offsets below; stats_layout() hands the offsets to JS.
//
// Columns cut the run into stretches of consecutive gaps on a log scale: column
// 0 holds gaps 0..65, and column c (c >= 1) starts at gap floor(64 * 2^(c/24)).
const COL_PER_OCT: f64 = 24.0;
const COL_FIRST: f64 = 64.0;
const COLS: usize = 40 * 24; // 64 * 2^40 gaps is far past the end of the sieve
const COL_SLOTS: usize = 160; // per column, by half the gap (gap 1 in slot 0); the last slot takes 318 and up
const NORM_BINS: usize = 160; // gap / ln p, in steps of NORM_BIN from 0 to 8
const NORM_BIN: f64 = 0.05;
const CHANGE_RANGE: i64 = 240; // next gap minus this gap, -240..240
const CHANGE_BINS: usize = 2 * CHANGE_RANGE as usize + 1;
const RUN_MAX: usize = 12; // runs of equal gaps are counted by length, 12 and up together
const DOT_CAP: u32 = 60_000; // runs of 3, and of 4, kept for the chart; longer runs are all kept
const CRAMER_FROM: u64 = 11; // below this, (ln p)^2 is too small for the ratio to mean anything

const S_COL_HIST: usize = 0; // COLS x COL_SLOTS gap counts
const S_COL_COUNT: usize = S_COL_HIST + COLS * COL_SLOTS; // gaps in each column
const S_COL_GAP_SUM: usize = S_COL_COUNT + COLS; // their sum
const S_COL_START: usize = S_COL_GAP_SUM + COLS; // the prime the column's first gap starts at
const S_COL_END: usize = S_COL_START + COLS; // the prime its last gap ends at
const S_COL_SEXY: usize = S_COL_END + COLS; // primes p in the column with p + 6 prime
const S_COL_RMAX: usize = S_COL_SEXY + COLS; // largest gap / (ln p)^2 in the column (p >= 11)
const S_NORM: usize = S_COL_RMAX + COLS; // NORM_BINS, each gap spread over [g-1, g+1] / ln p
const S_NORM_N: usize = S_NORM + NORM_BINS;
const S_NORM_SUM: usize = S_NORM_N + 1;
const S_CHANGE: usize = S_NORM_SUM + 1; // CHANGE_BINS
const S_CHANGE_N: usize = S_CHANGE + CHANGE_BINS;
const S_CHANGE_SUM: usize = S_CHANGE_N + 1;
const S_RUN_COUNT: usize = S_CHANGE_SUM + 1; // RUN_MAX + 1, by run length
const S_RUN_FIRST_P: usize = S_RUN_COUNT + RUN_MAX + 1; // where each length first happened
const S_RUN_FIRST_GAP: usize = S_RUN_FIRST_P + RUN_MAX + 1; // ...and with which gap
const S_RUN_OPEN: usize = S_RUN_FIRST_GAP + RUN_MAX + 1; // equal gaps in the run still going
const S_COLS_USED: usize = S_RUN_OPEN + 1;
const S_LEN: usize = S_COLS_USED + 1;
const STATS_STATE: usize = 8; // numbers after the stats block in export_state(): see there

/// First gap index of column `c`.
fn col_start(c: usize) -> u64 {
    if c == 0 {
        0
    } else {
        (COL_FIRST * (c as f64 / COL_PER_OCT).exp2()).floor() as u64
    }
}

#[wasm_bindgen]
pub struct PrimeEngine {
    // The history: primes below `history_end`, as gaps
    chunks: Vec<Box<[u8]>>, // gap g lives at chunks[g >> 20][g & mask], as half of prime g+1 minus prime g
    marks: Vec<u32>,        // marks[k] is the value of prime number k * 1024
    stored: usize,          // primes in the history
    history_end: u64,
    window: Vec<u32>,       // history primes decoded for JS (see fill_window)
    // Beyond the history: gaps found but not yet counted. Dropped once they are.
    stream: Vec<u16>,
    stream_start: u64,      // index of the gap in stream[0]
    count: u64,             // primes found so far, kept or not
    last_prime: u64,        // the newest of them
    // Grid statistics
    freq: Vec<f64>,
    disc_at: Vec<f64>,
    last_seen: Vec<f64>,
    discovery_history: Vec<u32>,
    // Each time the largest on-grid gap grows: its cell key, gap index and starting prime
    largest_keys: Vec<u32>,
    largest_idxs: Vec<f64>,
    largest_primes: Vec<f64>,
    largest_cell: i32,
    // Totals per gap size, for the whole run
    gap_counts: Vec<f64>, // how many gaps of each size
    first_at: Vec<f64>,   // the prime each size first follows; 0 if not met yet
    records: Vec<f64>,    // record gaps, flattened: gap, starting prime, gap, starting prime, ...
    max_gap: u32,
    twins: f64,
    // Per-tick event buffers (read by JS after each tick)
    updated_keys: Vec<u32>,
    new_disc_keys: Vec<u32>,
    new_disc_idxs: Vec<f64>,
    new_disc_intervals: Vec<f64>,
    recent: Vec<u16>,     // ring of the tick's newest gaps
    recent_total: u32,    // gaps counted this tick
    // Scalars
    current_index: u64,   // gaps counted so far
    cursor_prime: u64,    // the prime gap number `current_index` starts at
    max_freq: f64,
    unique_pairs: u32,
    last_discovery_idx: u64,
    // Sieve state
    sieve_pos: u64,      // first integer of the next segment (a multiple of SEG_SPAN)
    seg: Vec<u8>,        // the segment's bits
    wheel: Vec<u8>,      // the repeating 3·5·7·11·13 pattern
    base: Vec<u32>,      // the primes below BASE_LIMIT found so far, which the sieve crosses out with
    base_next: Vec<u32>, // for each sieving prime in use (from 17 up): bit offset of its next multiple
    // Statistics for the views (see S_*)
    stats: Vec<f64>,
    col: usize,          // the column gap `current_index` falls in
    col_next: u64,       // first gap of the column after it
    ln_p: f64,           // ln of a recent prime, refreshed every 256 gaps
    run_gap: u32,        // equal-gap runs: the gap repeating,
    run_len: u32,        // how many times so far,
    run_start: u64,      // and the prime the run starts at
    dots: Vec<f64>,      // runs of 3+ for the chart, flattened: starting prime, length, gap
    dots3: u32,
    dots4: u32,
}

#[wasm_bindgen]
impl PrimeEngine {
    #[wasm_bindgen(constructor)]
    pub fn new() -> PrimeEngine {
        PrimeEngine::with_history(HISTORY_END)
    }

    /// An engine for replaying a run from the first prime. It keeps no history
    /// (the live engine has that), only the running totals.
    pub fn replay() -> PrimeEngine {
        PrimeEngine::with_history(SEG_SPAN)
    }

    // ─── Tick: count n new gaps ─────────────────────────────────
    pub fn tick(&mut self, n: u32) -> u32 {
        self.advance(n, true)
    }

    // ─── Catch up: n gaps, counted but not reported ─────────────
    /// Like tick, but leaves the per-tick event buffers empty. For rebuilding a
    /// saved run a slice at a time, so the page can keep drawing while it does.
    pub fn catch_up(&mut self, n: u32) -> u32 {
        self.advance(n, false)
    }

    pub fn grid_size(&self) -> u32 {
        GRID_SIZE
    }

    // ─── Where the run has got to ───────────────────────────────
    /// Gaps counted so far. (A float, because past the history it outgrows 32 bits.)
    pub fn current_index(&self) -> f64 {
        self.current_index as f64
    }
    /// The prime the next gap starts at.
    pub fn current_prime(&self) -> f64 {
        self.cursor_prime as f64
    }
    /// True once every prime below 2^48 has been counted: the sieve goes no further.
    pub fn limit_reached(&self) -> bool {
        self.sieve_pos >= SIEVE_END && self.count < self.current_index + 3
    }
    /// True once the sieve has passed the end of the history, so no more primes will be kept.
    pub fn history_complete(&self) -> bool {
        self.sieve_pos >= self.history_end
    }

    // ─── Reading the history back ───────────────────────────────
    /// How many primes are kept. These are the ones prime_at and fill_window can reach.
    pub fn primes_len(&self) -> u32 {
        self.stored as u32
    }

    /// The value of history prime number `i` (prime 0 is 2), or 0 if it is not kept.
    /// A few hundred additions at most; for reading many in a row use fill_window.
    pub fn prime_at(&self, i: u32) -> u32 {
        let i = i as usize;
        if i >= self.stored {
            return 0;
        }
        let mark = i >> MARK_BITS;
        let mut p = self.marks[mark];
        for g in (mark << MARK_BITS)..i {
            p += self.kept_gap(g);
        }
        p
    }

    /// Decode history primes `from .. from + count` into the window buffer, as far
    /// as they are kept and up to 262,144 at a time. Returns how many were written;
    /// read them at window_ptr().
    pub fn fill_window(&mut self, from: u32, count: u32) -> u32 {
        self.window.clear();
        let from = from as usize;
        if from >= self.stored {
            return 0;
        }
        let n = (count as usize).min(WINDOW_MAX).min(self.stored - from);
        let mut p = self.prime_at(from as u32);
        self.window.push(p);
        for g in from..from + n - 1 {
            p += self.kept_gap(g);
            self.window.push(p);
        }
        n as u32
    }
    pub fn window_ptr(&self) -> *const u32 {
        self.window.as_ptr()
    }

    // ─── Saving a run that has gone past the history ────────────
    /// Everything needed to pick the run up where it is, as a list of numbers: the
    /// position and every running total. (Below the end of the history the gap
    /// index alone is enough: catch_up() rebuilds the rest.)
    pub fn export_state(&self) -> Vec<f64> {
        let found = self.discovery_history.len();
        let mut s = Vec::with_capacity(
            STATE_HEAD + 4 * found + 3 * self.largest_keys.len() + 2 * SIZE_SLOTS + self.records.len() + S_LEN + STATS_STATE + self.dots.len(),
        );
        s.push(STATE_VERSION);
        s.push(self.current_index as f64);
        s.push(self.cursor_prime as f64);
        s.push(self.max_freq);
        s.push(self.unique_pairs as f64);
        s.push(self.last_discovery_idx as f64);
        s.push(self.twins);
        s.push(self.max_gap as f64);
        s.push(found as f64);
        s.push(self.largest_keys.len() as f64);
        s.push((self.records.len() / 2) as f64);
        s.push((self.dots.len() / 3) as f64);
        for &key in &self.discovery_history {
            let k = key as usize;
            s.extend_from_slice(&[key as f64, self.freq[k], self.disc_at[k], self.last_seen[k]]);
        }
        for i in 0..self.largest_keys.len() {
            s.extend_from_slice(&[self.largest_keys[i] as f64, self.largest_idxs[i], self.largest_primes[i]]);
        }
        s.extend_from_slice(&self.gap_counts);
        s.extend_from_slice(&self.first_at);
        s.extend_from_slice(&self.records);
        s.extend_from_slice(&self.stats);
        s.extend_from_slice(&[
            self.col as f64,
            self.ln_p,
            self.run_gap as f64,
            self.run_len as f64,
            self.run_start as f64,
            self.dots3 as f64,
            self.dots4 as f64,
            0.0, // spare
        ]);
        s.extend_from_slice(&self.dots);
        s
    }

    /// Pick up a run saved with export_state(). The history has to be complete
    /// first (catch_up until history_complete()), since the state holds totals,
    /// not primes. False, with nothing changed, if the state does not fit.
    pub fn import_state(&mut self, s: &[f64]) -> bool {
        if s.len() < STATE_HEAD || s[0] != STATE_VERSION || !self.history_complete() {
            return false;
        }
        let whole = |v: f64| v >= 0.0 && v.fract() == 0.0 && v < SIEVE_END as f64;
        if !s[1..STATE_HEAD].iter().all(|&v| whole(v)) {
            return false;
        }
        let (index, prime) = (s[1] as u64, s[2] as u64);
        let (found, largest, records, dots) = (s[8] as usize, s[9] as usize, s[10] as usize, s[11] as usize);
        let kept_gaps = self.stored as u64 - 1;
        if s.len() != STATE_HEAD + 4 * found + 3 * largest + 2 * SIZE_SLOTS + 2 * records + S_LEN + STATS_STATE + 3 * dots
            || found > GRID_CELLS
            || index < kept_gaps
            || prime < self.history_end
            || prime % 2 == 0
        {
            return false;
        }
        let cells = &s[STATE_HEAD..STATE_HEAD + 4 * found];
        if cells.chunks_exact(4).any(|c| !(c[0] >= 0.0 && c[0] < GRID_CELLS as f64 && c[0].fract() == 0.0)) {
            return false;
        }

        self.max_freq = s[3];
        self.unique_pairs = s[4] as u32;
        self.last_discovery_idx = s[5] as u64;
        self.twins = s[6];
        self.max_gap = s[7] as u32;

        self.freq.fill(0.0);
        self.disc_at.fill(-1.0);
        self.last_seen.fill(-1.0);
        self.discovery_history.clear();
        for c in cells.chunks_exact(4) {
            let k = c[0] as usize;
            self.discovery_history.push(c[0] as u32);
            self.freq[k] = c[1];
            self.disc_at[k] = c[2];
            self.last_seen[k] = c[3];
        }

        let mut at = STATE_HEAD + 4 * found;
        self.largest_keys.clear();
        self.largest_idxs.clear();
        self.largest_primes.clear();
        self.largest_cell = -1;
        for c in s[at..at + 3 * largest].chunks_exact(3) {
            let key = c[0] as u32;
            self.largest_keys.push(key);
            self.largest_idxs.push(c[1]);
            self.largest_primes.push(c[2]);
            self.largest_cell = (key % GRID_SIZE).max(key / GRID_SIZE) as i32;
        }
        at += 3 * largest;
        self.gap_counts.copy_from_slice(&s[at..at + SIZE_SLOTS]);
        at += SIZE_SLOTS;
        self.first_at.copy_from_slice(&s[at..at + SIZE_SLOTS]);
        at += SIZE_SLOTS;
        self.records.clear();
        self.records.extend_from_slice(&s[at..at + 2 * records]);
        at += 2 * records;
        self.stats.copy_from_slice(&s[at..at + S_LEN]);
        at += S_LEN;
        let st = &s[at..at + STATS_STATE];
        self.col = (st[0] as usize).min(COLS - 1);
        self.col_next = col_start(self.col + 1);
        self.ln_p = st[1];
        self.run_gap = st[2] as u32;
        self.run_len = st[3] as u32;
        self.run_start = st[4] as u64;
        self.dots3 = st[5] as u32;
        self.dots4 = st[6] as u32;
        at += STATS_STATE;
        self.dots.clear();
        self.dots.extend_from_slice(&s[at..]);

        self.updated_keys.clear();
        self.new_disc_keys.clear();
        self.new_disc_idxs.clear();
        self.new_disc_intervals.clear();
        self.recent_total = 0;
        self.current_index = index;
        self.cursor_prime = prime;
        self.seek(index, prime);
        true
    }

    // ─── Pointer / length getters for JS memory access ──────────
    pub fn freq_ptr(&self) -> *const f64 {
        self.freq.as_ptr()
    }
    pub fn disc_at_ptr(&self) -> *const f64 {
        self.disc_at.as_ptr()
    }
    pub fn last_seen_ptr(&self) -> *const f64 {
        self.last_seen.as_ptr()
    }

    pub fn discovery_history_ptr(&self) -> *const u32 {
        self.discovery_history.as_ptr()
    }
    pub fn discovery_history_len(&self) -> u32 {
        self.discovery_history.len() as u32
    }

    pub fn largest_keys_ptr(&self) -> *const u32 {
        self.largest_keys.as_ptr()
    }
    pub fn largest_idxs_ptr(&self) -> *const f64 {
        self.largest_idxs.as_ptr()
    }
    pub fn largest_primes_ptr(&self) -> *const f64 {
        self.largest_primes.as_ptr()
    }
    pub fn largest_len(&self) -> u32 {
        self.largest_keys.len() as u32
    }

    /// Per gap size (slot = half the gap; gap 1 is slot 0): how many there have been.
    pub fn gap_counts_ptr(&self) -> *const f64 {
        self.gap_counts.as_ptr()
    }
    /// Per gap size: the prime it first follows, 0 if it has not turned up.
    pub fn first_at_ptr(&self) -> *const f64 {
        self.first_at.as_ptr()
    }
    pub fn size_slots(&self) -> u32 {
        SIZE_SLOTS as u32
    }
    /// The record gaps so far, as pairs: gap, starting prime.
    pub fn records_ptr(&self) -> *const f64 {
        self.records.as_ptr()
    }
    pub fn records_len(&self) -> u32 {
        (self.records.len() / 2) as u32
    }
    pub fn max_gap(&self) -> u32 {
        self.max_gap
    }
    pub fn twin_count(&self) -> f64 {
        self.twins
    }

    pub fn updated_keys_ptr(&self) -> *const u32 {
        self.updated_keys.as_ptr()
    }
    pub fn updated_keys_len(&self) -> u32 {
        self.updated_keys.len() as u32
    }

    pub fn new_disc_keys_ptr(&self) -> *const u32 {
        self.new_disc_keys.as_ptr()
    }
    pub fn new_disc_idxs_ptr(&self) -> *const f64 {
        self.new_disc_idxs.as_ptr()
    }
    pub fn new_disc_intervals_ptr(&self) -> *const f64 {
        self.new_disc_intervals.as_ptr()
    }
    pub fn new_disc_len(&self) -> u32 {
        self.new_disc_keys.len() as u32
    }

    /// The newest gaps of the last tick, in a ring of recent_size() entries: the
    /// tick's gap number k is at index k % recent_size(), and recent_total() says
    /// how many gaps the tick counted.
    pub fn recent_ptr(&self) -> *const u16 {
        self.recent.as_ptr()
    }
    pub fn recent_size(&self) -> u32 {
        RECENT as u32
    }
    pub fn recent_total(&self) -> u32 {
        self.recent_total
    }

    pub fn max_freq(&self) -> f64 {
        self.max_freq
    }

    // ─── Statistics for the views ───────────────────────────────
    /// The statistics block (see S_*), stats_len() numbers.
    pub fn stats_ptr(&self) -> *const f64 {
        self.stats.as_ptr()
    }
    pub fn stats_len(&self) -> u32 {
        S_LEN as u32
    }
    /// The block's layout, in this order: the S_* offsets col_hist, col_count,
    /// col_gap_sum, col_start, col_end, col_sexy, col_rmax, norm, norm_n, norm_sum,
    /// change, change_n, change_sum, run_count, run_first_p, run_first_gap, run_open,
    /// cols_used; then COLS, COL_SLOTS, NORM_BINS, NORM_BIN, CHANGE_RANGE, RUN_MAX.
    pub fn stats_layout(&self) -> Vec<f64> {
        [
            S_COL_HIST, S_COL_COUNT, S_COL_GAP_SUM, S_COL_START, S_COL_END, S_COL_SEXY, S_COL_RMAX,
            S_NORM, S_NORM_N, S_NORM_SUM, S_CHANGE, S_CHANGE_N, S_CHANGE_SUM,
            S_RUN_COUNT, S_RUN_FIRST_P, S_RUN_FIRST_GAP, S_RUN_OPEN, S_COLS_USED,
            COLS, COL_SLOTS, NORM_BINS,
        ]
        .iter()
        .map(|&v| v as f64)
        .chain([NORM_BIN, CHANGE_RANGE as f64, RUN_MAX as f64])
        .collect()
    }
    /// Runs of 3+ equal gaps for the chart, as triples: starting prime, length, gap.
    pub fn dots_ptr(&self) -> *const f64 {
        self.dots.as_ptr()
    }
    pub fn dots_len(&self) -> u32 {
        (self.dots.len() / 3) as u32
    }
    pub fn unique_pairs(&self) -> u32 {
        self.unique_pairs
    }
}

// ─── Private implementation ─────────────────────────────────────
impl PrimeEngine {
    /// An engine whose history stops at `history_end` (a multiple of SEG_SPAN).
    /// Only the tests use anything but HISTORY_END: a short history gets them to
    /// the part beyond it quickly.
    fn with_history(history_end: u64) -> PrimeEngine {
        assert!(history_end % SEG_SPAN == 0 && history_end > INITIAL_SIEVE_LIMIT as u64);
        let mut engine = PrimeEngine {
            chunks: Vec::new(),
            marks: Vec::new(),
            stored: 0,
            history_end,
            window: Vec::with_capacity(WINDOW_MAX),
            stream: Vec::new(),
            stream_start: 0,
            count: 0,
            last_prime: 0,
            freq: vec![0.0; GRID_CELLS],
            disc_at: vec![-1.0; GRID_CELLS],
            last_seen: vec![-1.0; GRID_CELLS],
            discovery_history: Vec::with_capacity(4000),
            largest_keys: Vec::with_capacity(GRID_SIZE as usize),
            largest_idxs: Vec::with_capacity(GRID_SIZE as usize),
            largest_primes: Vec::with_capacity(GRID_SIZE as usize),
            largest_cell: -1,
            gap_counts: vec![0.0; SIZE_SLOTS],
            first_at: vec![0.0; SIZE_SLOTS],
            records: Vec::with_capacity(200),
            max_gap: 0,
            twins: 0.0,
            updated_keys: Vec::with_capacity(512),
            new_disc_keys: Vec::with_capacity(64),
            new_disc_idxs: Vec::with_capacity(64),
            new_disc_intervals: Vec::with_capacity(64),
            recent: vec![0u16; RECENT],
            recent_total: 0,
            current_index: 0,
            cursor_prime: 2,
            max_freq: 1.0,
            unique_pairs: 0,
            last_discovery_idx: 0,
            sieve_pos: 0,
            seg: vec![0u8; SEG_BYTES],
            wheel: vec![0xffu8; WHEEL_BYTES],
            base: Vec::with_capacity(9600), // there are 9592 primes below 100,000; it grows to 1,077,871
            base_next: Vec::with_capacity(6600),
            stats: vec![0.0; S_LEN],
            col: 0,
            col_next: col_start(1),
            ln_p: 0.0,
            run_gap: 0,
            run_len: 0,
            run_start: 0,
            dots: Vec::new(),
            dots3: 0,
            dots4: 0,
        };
        // Bit k of the wheel stands for the odd number 2k + 1. Clear every multiple.
        for q in [3usize, 5, 7, 11, 13] {
            let mut bit = q / 2;
            while bit < WHEEL_BYTES * 8 {
                engine.wheel[bit >> 3] &= !(1u8 << (bit & 7));
                bit += q;
            }
        }
        engine.simple_sieve(INITIAL_SIEVE_LIMIT);
        engine
    }

    /// History gap `g` (prime g+1 minus prime g). Gap 0, from 2 to 3, is the one
    /// odd gap; it is stored as 1, which is also its cell on the grid.
    #[inline]
    fn kept_gap(&self, g: usize) -> u32 {
        let half = self.chunks[g >> CHUNK_BITS][g & CHUNK_MASK] as u32;
        if g == 0 {
            1
        } else {
            2 * half
        }
    }

    /// Gap `g`, from the history or, beyond it, from the gaps waiting to be counted.
    #[inline]
    fn gap(&self, g: u64) -> u32 {
        if g + 1 < self.stored as u64 {
            self.kept_gap(g as usize)
        } else {
            self.stream[(g - self.stream_start) as usize] as u32
        }
    }

    /// Take in the next prime the sieve has found.
    #[inline]
    fn push_prime(&mut self, p: u64) {
        let keep = p < self.history_end;
        if self.count > 0 {
            let gap = p - self.last_prime;
            if keep {
                let g = self.stored - 1;
                if g >> CHUNK_BITS == self.chunks.len() {
                    self.chunks.push(vec![0u8; CHUNK].into_boxed_slice());
                }
                self.chunks[g >> CHUNK_BITS][g & CHUNK_MASK] = if g == 0 { 1 } else { (gap >> 1) as u8 };
            } else {
                self.stream.push(gap as u16);
            }
        }
        if keep {
            if self.stored & MARK_MASK == 0 {
                self.marks.push(p as u32);
            }
            self.stored += 1;
            self.stream_start = self.stored as u64 - 1; // where the gaps after the history will start
        }
        if p > INITIAL_SIEVE_LIMIT as u64 && p < BASE_LIMIT {
            self.base.push(p as u32);
        }
        self.last_prime = p;
        self.count += 1;
    }

    /// Count the next `n` gaps (fewer if the range runs out) and return how many.
    fn advance(&mut self, n: u32, live: bool) -> u32 {
        self.updated_keys.clear();
        self.new_disc_keys.clear();
        self.new_disc_idxs.clear();
        self.new_disc_intervals.clear();
        self.recent_total = 0;

        let mut taken = 0u32;
        while taken < n {
            // Counting gap i looks at gap i + 1 as well, so primes i .. i + 2 must be known
            if self.count < self.current_index + 3 {
                if self.sieve_pos >= SIEVE_END {
                    break;
                }
                self.sieve_next_segment();
                continue;
            }
            self.count_gap(self.current_index, live);
            self.current_index += 1;
            taken += 1;
        }
        taken
    }

    /// Count gap `i` into the per-size totals, and the pair (gap i, gap i+1) into
    /// the grid. `live` also reports it in the per-tick event buffers.
    fn count_gap(&mut self, i: u64, live: bool) {
        let g1 = self.gap(i);
        let g2 = self.gap(i + 1);
        let start = self.cursor_prime;
        self.cursor_prime = start + g1 as u64;

        // Per-size totals
        let slot = (g1 >> 1) as usize;
        self.gap_counts[slot] += 1.0;
        if g1 == 2 {
            self.twins += 1.0;
        }
        if self.first_at[slot] == 0.0 {
            self.first_at[slot] = start as f64;
            if g1 > self.max_gap {
                self.max_gap = g1;
                self.records.push(g1 as f64);
                self.records.push(start as f64);
            }
        }
        self.recent[self.recent_total as usize & (RECENT - 1)] = g1 as u16;
        self.recent_total += 1;
        self.count_stats(i, start, g1, g2);

        // The grid: a gap's cell is half its size; the gap of 1 sits at 1
        let x = if g1 <= 1 { g1 } else { g1 / 2 };
        let y = if g2 <= 1 { g2 } else { g2 / 2 };
        if x >= GRID_SIZE || y >= GRID_SIZE {
            return;
        }
        let key = y * GRID_SIZE + x;
        let k = key as usize;
        let at = i as f64;

        self.last_seen[k] = at;
        if live {
            self.updated_keys.push(key);
        }

        let cell = x.max(y) as i32;
        if cell > self.largest_cell {
            self.largest_cell = cell;
            self.largest_keys.push(key);
            self.largest_idxs.push(at);
            self.largest_primes.push(start as f64);
        }

        let prev = self.freq[k];
        if prev == 0.0 {
            self.unique_pairs += 1;
            self.disc_at[k] = at;
            self.discovery_history.push(key);
            if live {
                self.new_disc_keys.push(key);
                self.new_disc_idxs.push(at);
                self.new_disc_intervals.push((i - self.last_discovery_idx) as f64);
            }
            self.last_discovery_idx = i;
        }

        let next = prev + 1.0;
        self.freq[k] = next;
        if next > self.max_freq {
            self.max_freq = next;
        }
    }

    /// Count gap `i` (from prime `p`, `g1` wide, followed by a gap of `g2`) into the
    /// statistics for the views.
    fn count_stats(&mut self, i: u64, p: u64, g1: u32, g2: u32) {
        while i >= self.col_next && self.col < COLS - 1 {
            self.col += 1;
            self.col_next = col_start(self.col + 1);
        }
        let c = self.col;
        let s = &mut self.stats;
        if s[S_COL_COUNT + c] == 0.0 {
            s[S_COL_START + c] = p as f64;
            s[S_COLS_USED] = (c + 1) as f64;
        }
        s[S_COL_HIST + c * COL_SLOTS + ((g1 >> 1) as usize).min(COL_SLOTS - 1)] += 1.0;
        s[S_COL_COUNT + c] += 1.0;
        s[S_COL_GAP_SUM + c] += g1 as f64;
        s[S_COL_END + c] = (p + g1 as u64) as f64;
        // p + 6 is prime: one gap of 6, or 2 then 4, or 4 then 2
        if g1 == 6 || (g1 == 2 && g2 == 4) || (g1 == 4 && g2 == 2) {
            s[S_COL_SEXY + c] += 1.0;
        }
        if i == 0 {
            return; // the gap of 1, from 2 to 3, is left out of everything below
        }

        // ln p changes slowly: worked out exactly for the first primes, then every 256 gaps
        if i < 4096 || i & 255 == 0 || self.ln_p == 0.0 {
            self.ln_p = (p as f64).ln();
        }
        let l = self.ln_p;
        let g = g1 as f64;

        // Normalized gaps. Gaps are even, so a gap g stands for the span [g-1, g+1];
        // spreading it over that span avoids a comb where bin edges and gap steps line up.
        s[S_NORM_N] += 1.0;
        s[S_NORM_SUM] += g / l;
        let (a, b) = ((g - 1.0) / l, (g + 1.0) / l);
        let top = NORM_BINS as f64 * NORM_BIN;
        if a < top {
            let w = 1.0 / (b - a);
            let k0 = (a / NORM_BIN) as usize;
            let k1 = ((b / NORM_BIN) as usize).min(NORM_BINS - 1);
            for k in k0..=k1 {
                let lo = k as f64 * NORM_BIN;
                let overlap = b.min(lo + NORM_BIN) - a.max(lo);
                if overlap > 0.0 {
                    s[S_NORM + k] += overlap * w;
                }
            }
        }

        // Gap change: the next gap minus this one
        let d = g2 as i64 - g1 as i64;
        s[S_CHANGE_N] += 1.0;
        s[S_CHANGE_SUM] += d as f64;
        if d.abs() <= CHANGE_RANGE {
            s[S_CHANGE + (d + CHANGE_RANGE) as usize] += 1.0;
        }

        // Cramér ratio, worked out exactly only when it might beat the column's best
        if p >= CRAMER_FROM && g / (l * l) > 0.98 * s[S_COL_RMAX + c] {
            let exact = (p as f64).ln();
            let r = g / (exact * exact);
            if r > s[S_COL_RMAX + c] {
                s[S_COL_RMAX + c] = r;
            }
        }

        // Runs of equal gaps
        if g1 == self.run_gap {
            self.run_len += 1;
        } else {
            self.close_run();
            self.run_gap = g1;
            self.run_len = 1;
            self.run_start = p;
        }
        self.stats[S_RUN_OPEN] = self.run_len as f64;
    }

    /// The run of equal gaps has ended: count it.
    fn close_run(&mut self) {
        let len = self.run_len;
        if len < 2 {
            return;
        }
        let k = (len as usize).min(RUN_MAX);
        let s = &mut self.stats;
        s[S_RUN_COUNT + k] += 1.0;
        if s[S_RUN_FIRST_P + k] == 0.0 {
            s[S_RUN_FIRST_P + k] = self.run_start as f64;
            s[S_RUN_FIRST_GAP + k] = self.run_gap as f64;
        }
        let keep = match len {
            3 => { self.dots3 += 1; self.dots3 <= DOT_CAP }
            4 => { self.dots4 += 1; self.dots4 <= DOT_CAP }
            l => l > 4,
        };
        if keep {
            self.dots.extend_from_slice(&[self.run_start as f64, len as f64, self.run_gap as f64]);
        }
    }

    /// Simple sieve of Eratosthenes up to `limit`. Used for initial bootstrap: it
    /// supplies both the first primes of the run and the first primes the
    /// segmented sieve crosses out with.
    fn simple_sieve(&mut self, limit: u32) {
        let size = (limit + 1) as usize;
        let mut is_prime = vec![true; size];
        is_prime[0] = false;
        if size > 1 {
            is_prime[1] = false;
        }

        let sqrt_limit = (limit as f64).sqrt() as u32;
        for i in 2..=sqrt_limit {
            if is_prime[i as usize] {
                let mut j = (i * i) as usize;
                while j < size {
                    is_prime[j] = false;
                    j += i as usize;
                }
            }
        }

        for i in 2..=limit {
            if is_prime[i as usize] {
                self.base.push(i);
                self.push_prime(i as u64);
            }
        }
        // The segmented sieve starts from 0 so its segments line up with the wheel.
        // It passes over the primes already listed here.
        self.sieve_pos = 0;
        self.base_next.clear();
    }

    /// Sieve on until at least `count` primes have been found (or the range ends).
    #[cfg(test)]
    fn ensure_primes(&mut self, count: u64) {
        while self.count < count && self.sieve_pos < SIEVE_END {
            self.sieve_next_segment();
        }
    }

    /// Point the sieve at the segment holding `prime`, which is prime number
    /// `index` and lies beyond the history, as if it had just found it.
    fn seek(&mut self, index: u64, prime: u64) {
        self.stream.clear();
        self.stream_start = index;
        self.count = index + 1;
        self.last_prime = prime;

        let low = prime - prime % SEG_SPAN;
        let high = low + SEG_SPAN;
        self.sieve_pos = low;
        // Every sieving prime starts at its first odd multiple in that segment
        self.base_next.clear();
        while FIRST_BASE + self.base_next.len() < self.base.len() {
            let p = self.base[FIRST_BASE + self.base_next.len()] as u64;
            let square = p * p;
            if square >= high {
                break;
            }
            let mut multiple = square;
            if square < low {
                multiple = low.div_ceil(p) * p;
                if multiple % 2 == 0 {
                    multiple += p;
                }
            }
            self.base_next.push(((multiple - low - 1) / 2) as u32);
        }
    }

    /// Sieve the segment starting at `sieve_pos` and take in its primes.
    ///
    /// Segments are taken in order, which is what lets each sieving prime keep a
    /// running offset (`base_next`) instead of being divided into every
    /// segment's start.
    fn sieve_next_segment(&mut self) {
        let low = self.sieve_pos;
        let high = low + SEG_SPAN;
        let mut seg = std::mem::take(&mut self.seg);

        // Beyond the history, gaps already counted are finished with: drop them
        let counted = (self.current_index.saturating_sub(self.stream_start) as usize).min(self.stream.len());
        if counted > 0 {
            self.stream.drain(..counted);
            self.stream_start += counted as u64;
        }

        // 1. Stamp in the wheel at the right phase: multiples of 3..13 are now gone.
        let mut phase = ((low >> 4) % WHEEL_BYTES as u64) as usize;
        let mut done = 0;
        while done < SEG_BYTES {
            let run = (WHEEL_BYTES - phase).min(SEG_BYTES - done);
            seg[done..done + run].copy_from_slice(&self.wheel[phase..phase + run]);
            done += run;
            phase = 0;
        }

        // 2. Bring in the primes whose square lands in this segment, starting at the
        //    square. They are always already in `base`: a prime is found long before
        //    the sieve reaches its square.
        while FIRST_BASE + self.base_next.len() < self.base.len() {
            let p = self.base[FIRST_BASE + self.base_next.len()] as u64;
            if p * p >= high {
                break;
            }
            self.base_next.push(((p * p - low - 1) / 2) as u32);
        }

        // 3. Cross out. Consecutive odd multiples are 2p apart, which is p bits.
        for (k, next) in self.base_next.iter_mut().enumerate() {
            let p = self.base[FIRST_BASE + k];
            let mut bit = *next;
            while bit < SEG_BITS {
                seg[(bit >> 3) as usize] &= !(1u8 << (bit & 7));
                bit += p;
            }
            *next = bit - SEG_BITS;
        }

        // 4. Collect: every bit still set is a prime. Anything at or below the last
        //    prime taken in is passed over: the bootstrap's range in the first
        //    segment (and the number 1), or the part before a seek()'s starting point.
        let after = self.last_prime;
        for (i, bytes) in seg.chunks_exact(8).enumerate() {
            let mut word = u64::from_le_bytes(bytes.try_into().unwrap());
            let first = low + ((i as u64) << 7) + 1;
            while word != 0 {
                let p = first + 2 * word.trailing_zeros() as u64;
                word &= word - 1;
                if p > after {
                    self.push_prime(p);
                }
            }
        }

        self.seg = seg;
        self.sieve_pos = high;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every prime up to `limit`, the slow and obvious way.
    fn plain_sieve(limit: usize) -> Vec<u32> {
        let mut composite = vec![false; limit + 1];
        let mut primes = Vec::new();
        for n in 2..=limit {
            if composite[n] {
                continue;
            }
            primes.push(n as u32);
            let mut m = n * n;
            while m <= limit {
                composite[m] = true;
                m += n;
            }
        }
        primes
    }

    /// The first `n` history primes, read back through fill_window the way the page does.
    fn read_back(engine: &mut PrimeEngine, n: usize, step: usize) -> Vec<u32> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let got = engine.fill_window(out.len() as u32, step.min(n - out.len()) as u32) as usize;
            assert!(got > 0, "ran out of primes at {}", out.len());
            out.extend_from_slice(&engine.window[..got]);
        }
        out
    }

    #[test]
    fn history_matches_a_plain_sieve() {
        // Spans the bootstrap, the first segment's passed-over start, several
        // segment joins, a gap-chunk join and many marks.
        let expected = plain_sieve(30_000_000);
        let mut engine = PrimeEngine::new();
        engine.ensure_primes(expected.len() as u64);
        assert!(engine.stored >= expected.len());
        assert_eq!(read_back(&mut engine, expected.len(), WINDOW_MAX), expected);
        // Windows that do not line up with marks or chunks read the same.
        assert_eq!(read_back(&mut engine, 1_500_000, 99_991), expected[..1_500_000]);
    }

    #[test]
    fn looks_up_single_primes() {
        let expected = plain_sieve(20_000_000);
        let mut engine = PrimeEngine::new();
        engine.ensure_primes(expected.len() as u64);
        for i in [0, 1, 2, 3, 1023, 1024, 1025, 9591, 9592, 65_535, 1_048_575, 1_048_576, 1_048_577, expected.len() - 1] {
            assert_eq!(engine.prime_at(i as u32), expected[i], "prime {i}");
        }
        let mut i = 7;
        while i < expected.len() {
            assert_eq!(engine.prime_at(i as u32), expected[i], "prime {i}");
            i += 104_729;
        }
        assert_eq!(engine.prime_at(engine.stored as u32), 0);
        assert_eq!(engine.fill_window(engine.stored as u32, 10), 0);
        // pi(10^8) = 5,761,455
        engine.ensure_primes(5_761_456);
        assert_eq!(engine.prime_at(5_761_454), 99_999_989);
        assert_eq!(engine.prime_at(5_761_455), 100_000_007);
    }

    #[test]
    fn keeps_one_byte_per_history_prime() {
        let mut engine = PrimeEngine::new();
        engine.ensure_primes(5_000_000);
        assert_eq!(engine.chunks.len(), (engine.stored - 1).div_ceil(CHUNK));
        assert_eq!(engine.marks.len(), engine.stored.div_ceil(1 << MARK_BITS));
        assert!(engine.stream.is_empty());
    }

    /// Every running total, worked out directly from a list of primes.
    #[derive(Debug, PartialEq)]
    struct Totals {
        index: u64,
        prime: u64,
        freq: Vec<f64>,
        disc_at: Vec<f64>,
        last_seen: Vec<f64>,
        history: Vec<u32>,
        largest: Vec<(u32, f64, f64)>,
        gap_counts: Vec<f64>,
        first_at: Vec<f64>,
        records: Vec<f64>,
        twins: f64,
        max_freq: f64,
    }

    fn direct(primes: &[u32], gaps: usize) -> Totals {
        let mut t = Totals {
            index: gaps as u64,
            prime: primes[gaps] as u64,
            freq: vec![0.0; GRID_CELLS],
            disc_at: vec![-1.0; GRID_CELLS],
            last_seen: vec![-1.0; GRID_CELLS],
            history: Vec::new(),
            largest: Vec::new(),
            gap_counts: vec![0.0; SIZE_SLOTS],
            first_at: vec![0.0; SIZE_SLOTS],
            records: Vec::new(),
            twins: 0.0,
            max_freq: 1.0,
        };
        let (mut best, mut widest) = (-1i32, 0u32);
        for i in 0..gaps {
            let g1 = primes[i + 1] - primes[i];
            let g2 = primes[i + 2] - primes[i + 1];
            let slot = (g1 / 2) as usize;
            t.gap_counts[slot] += 1.0;
            if g1 == 2 {
                t.twins += 1.0;
            }
            if t.first_at[slot] == 0.0 {
                t.first_at[slot] = primes[i] as f64;
            }
            if g1 > widest {
                widest = g1;
                t.records.extend_from_slice(&[g1 as f64, primes[i] as f64]);
            }
            let x = if g1 <= 1 { g1 } else { g1 / 2 };
            let y = if g2 <= 1 { g2 } else { g2 / 2 };
            if x >= GRID_SIZE || y >= GRID_SIZE {
                continue;
            }
            let key = (y * GRID_SIZE + x) as usize;
            t.last_seen[key] = i as f64;
            if x.max(y) as i32 > best {
                best = x.max(y) as i32;
                t.largest.push((key as u32, i as f64, primes[i] as f64));
            }
            if t.freq[key] == 0.0 {
                t.disc_at[key] = i as f64;
                t.history.push(key as u32);
            }
            t.freq[key] += 1.0;
            t.max_freq = t.max_freq.max(t.freq[key]);
        }
        t
    }

    fn totals(e: &PrimeEngine) -> Totals {
        Totals {
            index: e.current_index,
            prime: e.cursor_prime,
            freq: e.freq.clone(),
            disc_at: e.disc_at.clone(),
            last_seen: e.last_seen.clone(),
            history: e.discovery_history.clone(),
            largest: (0..e.largest_keys.len()).map(|i| (e.largest_keys[i], e.largest_idxs[i], e.largest_primes[i])).collect(),
            gap_counts: e.gap_counts.clone(),
            first_at: e.first_at.clone(),
            records: e.records.clone(),
            twins: e.twins,
            max_freq: e.max_freq,
        }
    }

    /// Tick the way the page does, in frames of different sizes, up to `gaps`.
    fn run(engine: &mut PrimeEngine, gaps: u64) {
        for n in [1u32, 199, 200, 2_000, 20_000, 100_000].iter().cycle() {
            if engine.current_index >= gaps {
                break;
            }
            let n = (*n).min((gaps - engine.current_index) as u32);
            assert_eq!(engine.tick(n), n);
            assert_eq!(engine.updated_keys.len() as u32 + (n - engine.updated_keys.len() as u32), n);
            assert_eq!(engine.recent_total, n);
        }
    }

    #[test]
    fn totals_match_a_direct_count() {
        let gaps = 2_000_000;
        let primes = plain_sieve(40_000_000);
        let expected = direct(&primes, gaps);

        // The whole run inside the history
        let mut kept = PrimeEngine::new();
        run(&mut kept, gaps as u64);
        assert_eq!(totals(&kept), expected);
        assert_eq!(kept.unique_pairs as usize, expected.history.len());

        // The same run with a history that stops early, so most of it is not kept
        let mut streamed = PrimeEngine::with_history(1 << 21);
        run(&mut streamed, gaps as u64);
        assert_eq!(totals(&streamed), expected);
        assert_eq!(streamed.stored, 155_611); // pi(2^21)
        assert!(streamed.history_complete());
        assert!(streamed.stream.len() < 200_000, "counted gaps should be dropped, {} waiting", streamed.stream.len());
        assert_eq!(streamed.prime_at(155_610), 2_097_143); // the last prime below 2^21
        assert_eq!(streamed.prime_at(155_611), 0); // nothing beyond is kept
        assert!(!streamed.limit_reached());

        // Rebuilding a saved run a slice at a time, the way the page does
        let mut rebuilt = PrimeEngine::with_history(1 << 21);
        while (rebuilt.current_index as usize) < gaps {
            let n = 37_003.min(gaps as u32 - rebuilt.current_index as u32);
            assert_eq!(rebuilt.catch_up(n), n);
            assert!(rebuilt.updated_keys.is_empty() && rebuilt.new_disc_keys.is_empty());
        }
        assert_eq!(totals(&rebuilt), expected);
    }

    #[test]
    fn statistics_match_a_direct_count() {
        let gaps = 3_000_000usize;
        let primes = plain_sieve(60_000_000);
        let mut e = PrimeEngine::with_history(1 << 21);
        run(&mut e, gaps as u64);
        let s = &e.stats;

        let mut col_count = vec![0.0; COLS];
        let mut col_hist = vec![0.0; COLS * COL_SLOTS];
        let mut col_sexy = vec![0.0; COLS];
        let mut col_rmax = vec![0.0f64; COLS];
        let mut change = vec![0.0; CHANGE_BINS];
        let mut runs = vec![0.0; RUN_MAX + 1];
        let mut first_p = vec![0.0; RUN_MAX + 1];
        let (mut run_gap, mut run_len, mut run_start) = (0u32, 0u32, 0u32);
        let mut col = 0usize;
        for i in 0..gaps {
            while i as u64 >= col_start(col + 1) {
                col += 1;
            }
            let p = primes[i];
            let g1 = primes[i + 1] - p;
            let g2 = primes[i + 2] - primes[i + 1];
            col_count[col] += 1.0;
            col_hist[col * COL_SLOTS + ((g1 / 2) as usize).min(COL_SLOTS - 1)] += 1.0;
            if primes[i + 1..i + 4].contains(&(p + 6)) {
                col_sexy[col] += 1.0;
            }
            if i == 0 {
                continue;
            }
            let d = g2 as i64 - g1 as i64;
            if d.abs() <= CHANGE_RANGE {
                change[(d + CHANGE_RANGE) as usize] += 1.0;
            }
            if p >= 11 {
                let l = (p as f64).ln();
                col_rmax[col] = col_rmax[col].max(g1 as f64 / (l * l));
            }
            if g1 == run_gap {
                run_len += 1;
            } else {
                if run_len >= 2 {
                    let k = (run_len as usize).min(RUN_MAX);
                    runs[k] += 1.0;
                    if first_p[k] == 0.0 {
                        first_p[k] = run_start as f64;
                    }
                }
                run_gap = g1;
                run_len = 1;
                run_start = p;
            }
        }
        let n = |at: usize, len: usize| s[at..at + len].to_vec();
        assert_eq!(n(S_COL_COUNT, COLS), col_count);
        assert_eq!(n(S_COL_HIST, COLS * COL_SLOTS), col_hist);
        assert_eq!(n(S_COL_SEXY, COLS), col_sexy);
        assert_eq!(n(S_COL_RMAX, COLS), col_rmax);
        assert_eq!(n(S_CHANGE, CHANGE_BINS), change);
        assert_eq!(n(S_RUN_COUNT, RUN_MAX + 1), runs);
        assert_eq!(n(S_RUN_FIRST_P, RUN_MAX + 1), first_p);
        assert_eq!(s[S_RUN_FIRST_P + 4], 9_843_019.0); // four equal gaps (of 30) first
        assert_eq!(s[S_CHANGE_N], (gaps - 1) as f64);
        assert_eq!(s[S_NORM_N], (gaps - 1) as f64);
        let mass: f64 = n(S_NORM, NORM_BINS).iter().sum();
        assert!(mass > 0.999 * (gaps - 1) as f64 && mass <= (gaps - 1) as f64 + 1e-6, "mass {mass}");
        assert!((s[S_NORM_SUM] / s[S_NORM_N] - 1.0).abs() < 0.08, "mean {}", s[S_NORM_SUM] / s[S_NORM_N]);
        assert_eq!(s[S_COLS_USED] as usize, col + 1);
        assert_eq!(s[S_COL_START], 2.0);
        assert_eq!(s[S_COL_END + col], primes[gaps] as f64);
        // Every run of 5+ is a dot; runs of 3 and 4 only up to the cap
        let dots: Vec<_> = e.dots.chunks_exact(3).collect();
        assert_eq!(dots.iter().filter(|d| d[1] >= 5.0).count() as f64, runs[5..].iter().sum::<f64>());
        assert!(dots.iter().filter(|d| d[1] == 3.0).count() as u32 <= DOT_CAP);
    }

    #[test]
    fn a_replay_engine_counts_the_same_without_a_history() {
        let mut live = PrimeEngine::with_history(1 << 22);
        let mut replay = PrimeEngine::replay();
        run(&mut live, 500_000);
        run(&mut replay, 500_000);
        assert_eq!(totals(&replay), totals(&live));
        assert_eq!(replay.stats, live.stats);
        assert!(replay.stored < 100_000);
    }

    #[test]
    fn the_newest_gaps_of_a_tick_can_be_read() {
        let primes = plain_sieve(3_000_000);
        let mut engine = PrimeEngine::with_history(1 << 20);
        engine.tick(100_000);
        let n = 10_000u32; // more than the ring holds
        engine.tick(n);
        assert_eq!(engine.recent_total, n);
        for k in (n as usize - RECENT)..n as usize {
            let i = 100_000 + k;
            assert_eq!(engine.recent[k & (RECENT - 1)] as u32, primes[i + 1] - primes[i], "gap {i}");
        }
    }

    #[test]
    fn a_saved_run_picks_up_where_it_left_off() {
        let primes = plain_sieve(40_000_000);
        let mut first = PrimeEngine::with_history(1 << 21);
        run(&mut first, 1_500_000);
        let state = first.export_state();

        // A new visit: the history is rebuilt, then the saved totals are put back
        let mut second = PrimeEngine::with_history(1 << 21);
        assert!(!second.import_state(&state), "the history is not there yet");
        while !second.history_complete() {
            second.catch_up(50_000);
        }
        assert!(second.import_state(&state));
        assert_eq!(totals(&second), totals(&first));
        assert_eq!(totals(&second), direct(&primes, 1_500_000));

        assert_eq!(second.stats, first.stats);
        assert_eq!(second.dots, first.dots);

        // ...and both carry on the same
        run(&mut first, 2_000_000);
        run(&mut second, 2_000_000);
        assert_eq!(totals(&second), totals(&first));
        assert_eq!(second.stats, first.stats);
        assert_eq!(second.dots, first.dots);
        assert_eq!(totals(&second), direct(&primes, 2_000_000));
        assert_eq!(second.unique_pairs, first.unique_pairs);
        assert_eq!(second.max_gap, first.max_gap);

        // A state that does not fit is refused and changes nothing
        let before = totals(&second);
        assert!(!second.import_state(&state[..state.len() - 1]));
        assert!(!second.import_state(&[]));
        let mut wrong = state.clone();
        wrong[0] = 99.0;
        assert!(!second.import_state(&wrong));
        assert_eq!(totals(&second), before);
    }

    #[test]
    #[ignore = "sieves everything below 2^32 and a little more: several seconds and about 200 MB"]
    fn runs_on_past_the_history() {
        let mut engine = PrimeEngine::new();
        while !engine.history_complete() {
            engine.catch_up(100_000);
        }
        assert_eq!(engine.stored, 203_280_221); // pi(2^32)
        assert_eq!(engine.prime_at(203_280_220), 4_294_967_291);
        assert_eq!(engine.chunks.len(), 194);

        // The next record lies about 335,000 primes past the history: 354, after 4,302,407,359
        assert_eq!(engine.max_gap, 336);
        while engine.max_gap < 354 {
            assert_eq!(engine.tick(100_000), 100_000);
        }
        let n = engine.records.len();
        assert_eq!(&engine.records[n - 4..], &[336.0, 3_842_610_773.0, 354.0, 4_302_407_359.0]);
        assert_eq!(n / 2, 35);
        assert!(engine.current_index > 203_280_219);
        assert!(engine.cursor_prime > 4_302_407_359);
        assert_eq!(engine.stored, 203_280_221, "nothing more is kept");
        assert_eq!(engine.gap_counts.iter().sum::<f64>(), engine.current_index as f64);
        assert_eq!(engine.first_at[278 / 2], 4_260_928_601.0);
        assert_eq!(engine.first_at[318 / 2], 0.0); // first seen after 4,372,999,721: not yet

        // Save here, and pick up in a fresh engine
        let state = engine.export_state();
        let mut again = PrimeEngine::new();
        while !again.history_complete() {
            again.catch_up(100_000);
        }
        assert!(again.import_state(&state));
        assert_eq!(totals(&again), totals(&engine));
        engine.tick(4_000_000);
        again.tick(4_000_000);
        assert_eq!(totals(&again), totals(&engine));
        assert_eq!(again.first_at[318 / 2], 4_372_999_721.0);
    }
}
