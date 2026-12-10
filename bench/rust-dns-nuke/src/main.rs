//! dnsnuke - a UDP DNS stress/flood tool. Pure std, no dependencies.
//!
//! Spawns N worker threads, each with its own UDP socket, each keeping up to
//! `inflight` queries outstanding at once. Names come from a built-in list or
//! a domain file (plain list or Tranco `rank,domain` CSV). Reports throughput,
//! a per-second timeline, latency percentiles, rcodes, timeouts, answers that
//! do not match their question, and the domains that failed most. Exits
//! non-zero when the target "fails" under load.
//!
//! usage:
//!   dnsnuke <host> <port> [--duration S] [--workers N] [--inflight K]
//!           [--timeout-ms M] [--random-sub] [--fail-p99-ms M]
//!           [--domains FILE] [--top N] [--qtypes A,AAAA] [--once]
//!           [--qps Q] [--max-loss-pct P] [--report N] [--no-timeline]

use std::collections::{HashMap, VecDeque};
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

// ---- config ---------------------------------------------------------------

struct Config {
    host: String,
    port: u16,
    duration: Duration,
    workers: usize,
    inflight: usize,
    timeout: Duration,
    random_sub: bool,
    fail_p99_ms: f64,
    max_loss_pct: f64,
    qps: f64, // total offered rate; 0 = flat out
    once: bool,
    qtypes: Vec<u16>,
    domains: Vec<String>,
    domains_src: String,
    timeline: bool,
    report_top: usize,
}

const USAGE: &str = "usage: dnsnuke <host> <port> [--duration S] [--workers N] [--inflight K] \
[--timeout-ms M] [--random-sub] [--fail-p99-ms M] [--domains FILE] [--top N] \
[--qtypes A,AAAA] [--once] [--qps Q] [--max-loss-pct P] [--report N] [--no-timeline]";

fn parse_args() -> Config {
    let mut a = std::env::args().skip(1);
    let host = a.next().unwrap_or_else(|| die("missing host"));
    let port: u16 = a
        .next()
        .unwrap_or_else(|| die("missing port"))
        .parse()
        .unwrap_or_else(|_| die("bad port"));
    let mut c = Config {
        host,
        port,
        duration: Duration::from_secs(15),
        workers: thread::available_parallelism().map(|n| n.get()).unwrap_or(4),
        inflight: 256,
        timeout: Duration::from_millis(2000),
        random_sub: false,
        fail_p99_ms: 1000.0,
        max_loss_pct: 0.0,
        qps: 0.0,
        once: false,
        qtypes: vec![1],
        domains: Vec::new(),
        domains_src: String::from("built-in"),
        timeline: true,
        report_top: 15,
    };
    let mut domains_file: Option<String> = None;
    let mut top: usize = 0;
    while let Some(flag) = a.next() {
        let mut val = || a.next().unwrap_or_else(|| die(&format!("{flag} needs a value")));
        match flag.as_str() {
            "--duration" => c.duration = Duration::from_secs_f64(num(&val(), "--duration")),
            "--workers" => c.workers = num::<usize>(&val(), "--workers").max(1),
            "--inflight" => c.inflight = num::<usize>(&val(), "--inflight").clamp(1, 60000),
            "--timeout-ms" => c.timeout = Duration::from_millis(num(&val(), "--timeout-ms")),
            "--random-sub" => c.random_sub = true,
            "--fail-p99-ms" => c.fail_p99_ms = num(&val(), "--fail-p99-ms"),
            "--max-loss-pct" => c.max_loss_pct = num(&val(), "--max-loss-pct"),
            "--qps" => c.qps = num(&val(), "--qps"),
            "--once" => c.once = true,
            "--qtypes" => c.qtypes = parse_qtypes(&val()),
            "--domains" => domains_file = Some(val()),
            "--top" => top = num(&val(), "--top"),
            "--report" => c.report_top = num(&val(), "--report"),
            "--no-timeline" => c.timeline = false,
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => die(&format!("unknown flag {other}")),
        }
    }
    match domains_file {
        Some(path) => {
            c.domains = load_domains(&path, top);
            c.domains_src = path;
        }
        None => {
            c.domains = DOMAINS.iter().map(|s| s.to_string()).collect();
            if top > 0 {
                c.domains.truncate(top);
            }
        }
    }
    if c.domains.is_empty() {
        die("no usable domains");
    }
    c
}

fn num<T: std::str::FromStr>(s: &str, flag: &str) -> T {
    s.parse().unwrap_or_else(|_| die(&format!("bad value for {flag}: {s}")))
}

fn die(msg: &str) -> ! {
    eprintln!("error: {msg}");
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn parse_qtypes(s: &str) -> Vec<u16> {
    let v: Vec<u16> = s
        .split(',')
        .filter(|t| !t.trim().is_empty())
        .map(|t| match t.trim().to_ascii_uppercase().as_str() {
            "A" => 1,
            "NS" => 2,
            "CNAME" => 5,
            "SOA" => 6,
            "PTR" => 12,
            "MX" => 15,
            "TXT" => 16,
            "AAAA" => 28,
            "SRV" => 33,
            "SVCB" => 64,
            "HTTPS" => 65,
            n => n.parse().unwrap_or_else(|_| die(&format!("unknown qtype {n}"))),
        })
        .collect();
    if v.is_empty() {
        die("--qtypes is empty");
    }
    v
}

fn qtype_name(t: u16) -> String {
    match t {
        1 => "A".into(),
        2 => "NS".into(),
        5 => "CNAME".into(),
        6 => "SOA".into(),
        12 => "PTR".into(),
        15 => "MX".into(),
        16 => "TXT".into(),
        28 => "AAAA".into(),
        33 => "SRV".into(),
        64 => "SVCB".into(),
        65 => "HTTPS".into(),
        n => format!("TYPE{n}"),
    }
}

/// One name per line, or Tranco-style `rank,domain`. Blank lines and `#`
/// comments are skipped; names that cannot be encoded are dropped.
fn load_domains(path: &str, top: usize) -> Vec<String> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| die(&format!("read {path}: {e}")));
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let name = line.rsplit(',').next().unwrap_or("").trim().trim_end_matches('.');
        let name = name.to_ascii_lowercase();
        let ok = !name.is_empty()
            && name.len() <= 240 // leaves room for a --random-sub label
            && name.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.is_ascii());
        if ok {
            out.push(name);
            if top > 0 && out.len() >= top {
                break;
            }
        }
    }
    out
}

// ---- tiny fast PRNG (xorshift64) ------------------------------------------

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

const DOMAINS: &[&str] = &[
    "google.com", "youtube.com", "facebook.com", "wikipedia.org", "amazon.com",
    "cloudflare.com", "github.com", "microsoft.com", "apple.com", "netflix.com",
    "baidu.com", "taobao.com", "qq.com", "bing.com", "reddit.com",
    "twitter.com", "instagram.com", "linkedin.com", "openwrt.org", "kernel.org",
];

// ---- DNS wire (query build + response parse) ------------------------------

fn build_query(buf: &mut Vec<u8>, id: u16, prefix: Option<u64>, name: &str, qtype: u16) {
    buf.clear();
    buf.extend_from_slice(&id.to_be_bytes());
    buf.extend_from_slice(&[0x01, 0x00]); // RD
    buf.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]); // QD=1
    if let Some(r) = prefix {
        // 8 lowercase letters -> cache-busting label
        buf.push(8);
        for i in 0..8 {
            buf.push(b'a' + ((r >> (i * 5)) % 26) as u8);
        }
    }
    for label in name.split('.') {
        if label.is_empty() {
            continue;
        }
        buf.push(label.len() as u8);
        buf.extend_from_slice(label.as_bytes());
    }
    buf.push(0);
    buf.extend_from_slice(&qtype.to_be_bytes());
    buf.extend_from_slice(&[0, 1]); // IN
}

/// Does the response's question section equal the query's (case-insensitive)?
/// Only checked when the response carries exactly one question.
fn question_matches(query: &[u8], resp: &[u8]) -> bool {
    let qd = u16::from_be_bytes([resp[4], resp[5]]);
    if qd != 1 {
        return true; // nothing to compare (e.g. FORMERR without question)
    }
    let q = &query[12..];
    if resp.len() < 12 + q.len() {
        return false;
    }
    resp[12..12 + q.len()].eq_ignore_ascii_case(q)
}

// ---- latency histogram (µs, ~0.8% precision, fixed memory) ----------------

const H_LIN: usize = 2048; // exact µs below 2.048 ms
const H_SUB: usize = 128;
const H_OCT: usize = 22; // up to ~2^33 µs
const H_LEN: usize = H_LIN + H_OCT * H_SUB;

struct Hist {
    b: Vec<u64>,
    n: u64,
    sum: u64,
    min: u64,
    max: u64,
}

impl Hist {
    fn new() -> Self {
        Hist { b: vec![0; H_LEN], n: 0, sum: 0, min: u64::MAX, max: 0 }
    }
    fn idx(v: u64) -> usize {
        if v < H_LIN as u64 {
            return v as usize;
        }
        let e = 63 - v.leading_zeros() as usize; // >= 11
        let sub = ((v >> (e - 7)) as usize) - H_SUB;
        (H_LIN + (e - 11) * H_SUB + sub).min(H_LEN - 1)
    }
    fn mid(i: usize) -> f64 {
        if i < H_LIN {
            return i as f64;
        }
        let k = i - H_LIN;
        let e = 11 + k / H_SUB;
        let lo = ((H_SUB + k % H_SUB) as u64) << (e - 7);
        lo as f64 + ((1u64 << (e - 7)) as f64) / 2.0
    }
    fn add(&mut self, us: u64) {
        self.b[Self::idx(us)] += 1;
        self.n += 1;
        self.sum += us;
        self.min = self.min.min(us);
        self.max = self.max.max(us);
    }
    fn merge(&mut self, o: &Hist) {
        for (a, b) in self.b.iter_mut().zip(&o.b) {
            *a += *b;
        }
        self.n += o.n;
        self.sum += o.sum;
        self.min = self.min.min(o.min);
        self.max = self.max.max(o.max);
    }
    /// percentile in ms
    fn pct(&self, p: f64) -> f64 {
        if self.n == 0 {
            return 0.0;
        }
        let want = ((p * self.n as f64).ceil() as u64).clamp(1, self.n);
        let mut acc = 0;
        for (i, &c) in self.b.iter().enumerate() {
            acc += c;
            if acc >= want {
                return (Self::mid(i).min(self.max as f64)) / 1000.0;
            }
        }
        self.max as f64 / 1000.0
    }
    fn mean_ms(&self) -> f64 {
        if self.n == 0 { 0.0 } else { self.sum as f64 / self.n as f64 / 1000.0 }
    }
}

// ---- counters: one cache-line-aligned block per worker, single writer -----

const C_SENT: usize = 0;
const C_OK: usize = 1; // NOERROR with >= 1 answer
const C_NODATA: usize = 2; // NOERROR, empty answer section
const C_NXDOMAIN: usize = 3;
const C_SERVFAIL: usize = 4;
const C_REFUSED: usize = 5;
const C_OTHER: usize = 6;
const C_TIMEOUT: usize = 7;
const C_SEND_ERR: usize = 8;
const C_MISMATCH: usize = 9; // id matched a live query, question did not
const C_LATE: usize = 10; // answer for an id no longer pending
const C_TRUNC: usize = 11;
const NC: usize = 12;

#[repr(align(128))]
struct WCtr {
    c: [AtomicU64; NC],
}

impl WCtr {
    fn new() -> Self {
        WCtr { c: std::array::from_fn(|_| AtomicU64::new(0)) }
    }
    #[inline]
    fn inc(&self, i: usize) {
        self.c[i].fetch_add(1, Ordering::Relaxed);
    }
    #[inline]
    fn add(&self, i: usize, n: u64) {
        self.c[i].fetch_add(n, Ordering::Relaxed);
    }
}

fn totals(ctrs: &[Arc<WCtr>]) -> [u64; NC] {
    let mut t = [0u64; NC];
    for w in ctrs {
        for (i, v) in t.iter_mut().enumerate() {
            *v += w.c[i].load(Ordering::Relaxed);
        }
    }
    t
}

// per-domain failure tally: [timeout, servfail, nxdomain, refused/other]
type FailMap = HashMap<u32, [u32; 4]>;

struct WorkerOut {
    hist: Hist,
    by_qt: Vec<Hist>, // indexed like cfg.qtypes
    fails: FailMap,
}

// ---- socket buffers (std has no setsockopt; declare it, no crates needed) --

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn set_bufs(sock: &UdpSocket, bytes: i32) {
    use std::os::unix::io::AsRawFd;
    extern "C" {
        fn setsockopt(fd: i32, level: i32, name: i32, val: *const std::ffi::c_void, len: u32) -> i32;
    }
    #[cfg(target_os = "linux")]
    let (sol, snd, rcv) = (1, 7, 8);
    #[cfg(target_os = "macos")]
    let (sol, snd, rcv) = (0xffff, 0x1001, 0x1002);
    let fd = sock.as_raw_fd();
    let p = &bytes as *const i32 as *const std::ffi::c_void;
    // SAFETY: valid fd, pointer to a live i32, correct length.
    unsafe {
        setsockopt(fd, sol, rcv, p, 4);
        setsockopt(fd, sol, snd, p, 4);
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn set_bufs(_sock: &UdpSocket, _bytes: i32) {}

// ---- worker ---------------------------------------------------------------

fn tally(fails: &mut FailMap, dom: u32, k: usize) {
    fails.entry(dom).or_insert([0; 4])[k] += 1;
}

struct Slot {
    seq: u64, // 0 = free
    t0: Instant,
    dom: u32,
    qt: u8, // index into cfg.qtypes
    q: Vec<u8>,
}

enum Work {
    Flood { end: Instant },
    Once { items: Vec<(u32, u8)>, pos: usize },
}

fn worker(
    cfg: Arc<Config>,
    target: SocketAddr,
    ctr: Arc<WCtr>,
    seed: u64,
    mut work: Work,
) -> WorkerOut {
    let mut out = WorkerOut {
        hist: Hist::new(),
        by_qt: cfg.qtypes.iter().map(|_| Hist::new()).collect(),
        fails: FailMap::new(),
    };
    let sock = match UdpSocket::bind(if target.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }) {
        Ok(s) => s,
        Err(_) => {
            ctr.inc(C_SEND_ERR);
            return out;
        }
    };
    set_bufs(&sock, 8 << 20);
    // recv blocks at most 1 ms: doubles as the idle wait when nothing is due
    sock.set_read_timeout(Some(Duration::from_millis(1))).ok();
    if sock.connect(target).is_err() {
        ctr.inc(C_SEND_ERR);
        return out;
    }

    let start = Instant::now();
    let mut rng = Rng::new(seed);
    let mut slots: Vec<Slot> = (0..65536)
        .map(|_| Slot { seq: 0, t0: start, dom: 0, qt: 0, q: Vec::new() })
        .collect();
    let mut order: VecDeque<(u16, u64)> = VecDeque::new(); // send order, for timeouts
    let mut live = 0usize;
    let mut seq = 0u64;
    let mut next_id: u16 = (seed >> 17) as u16;
    let mut rbuf = [0u8; 4096];
    let mut exhausted = false;

    let rate = if cfg.qps > 0.0 { cfg.qps / cfg.workers as f64 } else { 0.0 };
    let gap = if rate > 0.0 { Duration::from_secs_f64(1.0 / rate) } else { Duration::ZERO };
    let mut next_send = start;

    loop {
        let now = Instant::now();
        if let Work::Flood { end } = work {
            if now >= end {
                exhausted = true;
            }
        }

        // keep the window full (bounded burst so receiving is never starved)
        if !exhausted {
            let mut burst = 0;
            while live < cfg.inflight && burst < 64 {
                if rate > 0.0 {
                    if now < next_send {
                        break;
                    }
                    next_send += gap;
                    if next_send + Duration::from_millis(50) < now {
                        next_send = now; // never burst to "catch up" after a stall
                    }
                }
                let (dom, qt) = match &mut work {
                    Work::Flood { .. } => (
                        rng.below(cfg.domains.len()) as u32,
                        rng.below(cfg.qtypes.len()) as u8,
                    ),
                    Work::Once { items, pos } => {
                        if *pos >= items.len() {
                            exhausted = true;
                            break;
                        }
                        *pos += 1;
                        items[*pos - 1]
                    }
                };
                // live <= inflight <= 60000 < 65536, so a free id always exists
                while slots[next_id as usize].seq != 0 {
                    next_id = next_id.wrapping_add(1);
                }
                let id = next_id;
                next_id = next_id.wrapping_add(1);
                let prefix = if cfg.random_sub { Some(rng.next_u64()) } else { None };
                let slot = &mut slots[id as usize];
                build_query(&mut slot.q, id, prefix, &cfg.domains[dom as usize], cfg.qtypes[qt as usize]);
                match sock.send(&slot.q) {
                    Ok(_) => {
                        seq += 1;
                        slot.seq = seq;
                        slot.t0 = Instant::now();
                        slot.dom = dom;
                        slot.qt = qt;
                        live += 1;
                        order.push_back((id, seq));
                        ctr.inc(C_SENT);
                    }
                    Err(_) => {
                        ctr.inc(C_SEND_ERR);
                        break;
                    }
                }
                burst += 1;
            }
        }

        if exhausted && live == 0 {
            break;
        }

        // drain a batch of answers
        for _ in 0..64 {
            let n = match sock.recv(&mut rbuf) {
                Ok(n) => n,
                Err(_) => break, // nothing within 1 ms
            };
            if n < 12 || rbuf[2] & 0x80 == 0 {
                continue; // not a DNS response
            }
            let resp = &rbuf[..n];
            let id = u16::from_be_bytes([resp[0], resp[1]]);
            let slot = &mut slots[id as usize];
            if slot.seq == 0 {
                ctr.inc(C_LATE);
                continue;
            }
            if !question_matches(&slot.q, resp) {
                // wrong answer for this id (or a late answer to an older query
                // that used the same id): keep waiting for the real one
                ctr.inc(C_MISMATCH);
                continue;
            }
            let us = slot.t0.elapsed().as_micros() as u64;
            out.hist.add(us);
            out.by_qt[slot.qt as usize].add(us);
            let dom = slot.dom;
            slot.seq = 0;
            live -= 1;
            if resp[2] & 0x02 != 0 {
                ctr.inc(C_TRUNC);
            }
            let ancount = u16::from_be_bytes([resp[6], resp[7]]);
            match resp[3] & 0x0F {
                0 if ancount > 0 => ctr.inc(C_OK),
                0 => ctr.inc(C_NODATA),
                2 => {
                    ctr.inc(C_SERVFAIL);
                    tally(&mut out.fails, dom, 1);
                }
                3 => {
                    ctr.inc(C_NXDOMAIN);
                    tally(&mut out.fails, dom, 2);
                }
                5 => {
                    ctr.inc(C_REFUSED);
                    tally(&mut out.fails, dom, 3);
                }
                _ => {
                    ctr.inc(C_OTHER);
                    tally(&mut out.fails, dom, 3);
                }
            }
            if live == 0 {
                break;
            }
        }

        // expire timed-out queries (FIFO: oldest sends are at the front)
        let now = Instant::now();
        let mut expired = 0;
        while let Some(&(id, s)) = order.front() {
            let slot = &mut slots[id as usize];
            if slot.seq != s {
                order.pop_front(); // already answered
                continue;
            }
            if now.duration_since(slot.t0) < cfg.timeout {
                break;
            }
            slot.seq = 0;
            live -= 1;
            expired += 1;
            let dom = slot.dom;
            tally(&mut out.fails, dom, 0);
            order.pop_front();
        }
        if expired > 0 {
            ctr.add(C_TIMEOUT, expired);
        }
    }
    out
}

// ---- main -----------------------------------------------------------------

fn main() {
    let cfg = Arc::new(parse_args());
    let target: SocketAddr = (cfg.host.as_str(), cfg.port)
        .to_socket_addrs()
        .unwrap_or_else(|e| die(&format!("resolve target: {e}")))
        .next()
        .unwrap_or_else(|| die("no address for target"));

    let qt_names: Vec<String> = cfg.qtypes.iter().map(|&t| qtype_name(t)).collect();
    let mode = if cfg.once { "once" } else { "flood" };
    println!("== dnsnuke -> {target}  mode={mode}");
    println!(
        "   domains={} ({}) qtypes={} random_sub={}",
        cfg.domains.len(),
        cfg.domains_src,
        qt_names.join(","),
        cfg.random_sub
    );
    println!(
        "   workers={} inflight/worker={} (cap {}) timeout={:?} {}",
        cfg.workers,
        cfg.inflight,
        cfg.workers * cfg.inflight,
        cfg.timeout,
        if cfg.once {
            format!("queries={}", cfg.domains.len() * cfg.qtypes.len())
        } else {
            format!("duration={:?}", cfg.duration)
        }
    );
    if cfg.qps > 0.0 {
        println!("   offered rate = {:.0} q/s", cfg.qps);
    }

    let ctrs: Vec<Arc<WCtr>> = (0..cfg.workers).map(|_| Arc::new(WCtr::new())).collect();
    let done = Arc::new(AtomicUsize::new(0));
    let t0 = Instant::now();
    let end = t0 + cfg.duration;

    // --once: every (domain, qtype) pair exactly once; domains dealt
    // round-robin so each worker sends a mix of all qtypes
    let mut once_items: Vec<Vec<(u32, u8)>> = vec![Vec::new(); cfg.workers];
    if cfg.once {
        for d in 0..cfg.domains.len() as u32 {
            for qt in 0..cfg.qtypes.len() as u8 {
                once_items[d as usize % cfg.workers].push((d, qt));
            }
        }
    }

    let mut handles = Vec::new();
    for w in 0..cfg.workers {
        let cfg = cfg.clone();
        let ctr = ctrs[w].clone();
        let done = done.clone();
        let seed = 0x9E3779B97F4A7C15u64.wrapping_mul(w as u64 + 1)
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0));
        let work = if cfg.once {
            Work::Once { items: std::mem::take(&mut once_items[w]), pos: 0 }
        } else {
            Work::Flood { end }
        };
        handles.push(thread::spawn(move || {
            let r = worker(cfg, target, ctr, seed, work);
            done.fetch_add(1, Ordering::Relaxed);
            r
        }));
    }

    // per-second timeline while workers run
    if cfg.timeline {
        println!("\n   {:>5} {:>9} {:>9} {:>8} {:>8} {:>8} {:>8}", "t", "sent/s", "ans/s", "timeout", "srvfail", "late", "inflight");
    }
    let mut prev = [0u64; NC];
    let mut tick = 1u64;
    while done.load(Ordering::Relaxed) < cfg.workers {
        let next = t0 + Duration::from_secs(tick);
        while Instant::now() < next && done.load(Ordering::Relaxed) < cfg.workers {
            thread::sleep(Duration::from_millis(20));
        }
        let t = totals(&ctrs);
        if cfg.timeline {
            let ans = |x: &[u64; NC]| {
                x[C_OK] + x[C_NODATA] + x[C_NXDOMAIN] + x[C_SERVFAIL] + x[C_REFUSED] + x[C_OTHER]
            };
            let inflight = t[C_SENT].saturating_sub(ans(&t) + t[C_TIMEOUT]);
            let dt = (Instant::now() - (t0 + Duration::from_secs(tick - 1))).as_secs_f64().max(0.001);
            println!(
                "   {:>4}s {:>9.0} {:>9.0} {:>8} {:>8} {:>8} {:>8}",
                tick,
                (t[C_SENT] - prev[C_SENT]) as f64 / dt,
                (ans(&t) - ans(&prev)) as f64 / dt,
                t[C_TIMEOUT] - prev[C_TIMEOUT],
                t[C_SERVFAIL] - prev[C_SERVFAIL],
                t[C_LATE] - prev[C_LATE],
                inflight
            );
        }
        prev = t;
        tick += 1;
    }

    let mut hist = Hist::new();
    let mut by_qt: Vec<Hist> = cfg.qtypes.iter().map(|_| Hist::new()).collect();
    let mut fails = FailMap::new();
    for h in handles {
        if let Ok(o) = h.join() {
            hist.merge(&o.hist);
            for (a, b) in by_qt.iter_mut().zip(&o.by_qt) {
                a.merge(b);
            }
            for (d, v) in o.fails {
                let e = fails.entry(d).or_insert([0; 4]);
                for i in 0..4 {
                    e[i] += v[i];
                }
            }
        }
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let t = totals(&ctrs);
    let answered = t[C_OK] + t[C_NODATA] + t[C_NXDOMAIN] + t[C_SERVFAIL] + t[C_REFUSED] + t[C_OTHER];
    let sent = t[C_SENT];
    let loss = if sent > 0 { t[C_TIMEOUT] as f64 / sent as f64 * 100.0 } else { 0.0 };
    // for the flood, rate over the send window, not the trailing drain
    let window = if cfg.once { elapsed } else { cfg.duration.as_secs_f64().min(elapsed) };

    println!("\n== results ({elapsed:.1}s)");
    println!("   sent          {sent:>10}  ({:.0} q/s)", sent as f64 / window);
    println!("   answered      {answered:>10}  ({:.0} q/s)", answered as f64 / window);
    println!("     noerror     {:>10}  (+{} empty/NODATA)", t[C_OK], t[C_NODATA]);
    println!("     nxdomain    {:>10}", t[C_NXDOMAIN]);
    println!("     servfail    {:>10}", t[C_SERVFAIL]);
    println!("     refused     {:>10}", t[C_REFUSED]);
    println!("     other rcode {:>10}", t[C_OTHER]);
    println!("     truncated   {:>10}", t[C_TRUNC]);
    println!("   timeouts      {:>10}  ({loss:.3}% loss)", t[C_TIMEOUT]);
    println!("   late answers  {:>10}", t[C_LATE]);
    println!("   wrong question{:>10}", t[C_MISMATCH]);
    println!("   send errors   {:>10}", t[C_SEND_ERR]);
    if hist.n > 0 {
        println!(
            "   latency ms    min={:.2} p50={:.2} p90={:.2} p99={:.2} p99.9={:.2} max={:.1} mean={:.2}",
            hist.min as f64 / 1000.0,
            hist.pct(0.50),
            hist.pct(0.90),
            hist.pct(0.99),
            hist.pct(0.999),
            hist.max as f64 / 1000.0,
            hist.mean_ms()
        );
        if cfg.qtypes.len() > 1 {
            for (h, name) in by_qt.iter().zip(&qt_names) {
                if h.n > 0 {
                    println!(
                        "     {:<11} n={} p50={:.2} p90={:.2} p99={:.2} max={:.1} mean={:.2}",
                        name,
                        h.n,
                        h.pct(0.50),
                        h.pct(0.90),
                        h.pct(0.99),
                        h.max as f64 / 1000.0,
                        h.mean_ms()
                    );
                }
            }
        }
    }

    if cfg.report_top > 0 && !fails.is_empty() {
        let mut v: Vec<(u32, [u32; 4])> = fails.into_iter().collect();
        v.sort_by_key(|(d, c)| (std::cmp::Reverse(c[0] + c[1] + c[3]), std::cmp::Reverse(c[2]), *d));
        println!("\n== domains with failures ({} distinct)", v.len());
        println!("   {:<40} {:>8} {:>8} {:>8} {:>8}", "domain", "timeout", "srvfail", "nxdomain", "refused+");
        for (d, c) in v.iter().take(cfg.report_top) {
            println!(
                "   {:<40} {:>8} {:>8} {:>8} {:>8}",
                cfg.domains[*d as usize], c[0], c[1], c[2], c[3]
            );
        }
    }

    let p99 = hist.pct(0.99);
    let mut reasons: Vec<String> = Vec::new();
    if loss > cfg.max_loss_pct {
        reasons.push(format!("{} timeouts ({loss:.3}% loss)", t[C_TIMEOUT]));
    }
    if t[C_SERVFAIL] > 0 {
        reasons.push(format!("{} SERVFAIL", t[C_SERVFAIL]));
    }
    // a mismatch is only explainable as a late answer to a timed-out query
    if t[C_MISMATCH] > t[C_TIMEOUT] {
        reasons.push(format!("{} answers to the wrong question", t[C_MISMATCH]));
    }
    if t[C_SEND_ERR] > 0 {
        reasons.push(format!("{} send errors", t[C_SEND_ERR]));
    }
    if hist.n > 0 && p99 > cfg.fail_p99_ms {
        reasons.push(format!("p99 {p99:.0}ms > {:.0}ms", cfg.fail_p99_ms));
    }
    if hist.n == 0 {
        reasons.push("no answers at all".into());
    }
    let verdict = if reasons.is_empty() { "PASS" } else { "FAIL" };

    // one machine-readable line for scripts
    println!(
        "\nRESULT {{\"target\":\"{target}\",\"mode\":\"{mode}\",\"domains\":{},\"qtypes\":\"{}\",\
\"random_sub\":{},\"workers\":{},\"inflight\":{},\"offered_qps\":{:.0},\"elapsed\":{elapsed:.2},\
\"sent\":{sent},\"answered\":{answered},\"qps\":{:.0},\"noerror\":{},\"nodata\":{},\"nxdomain\":{},\
\"servfail\":{},\"refused\":{},\"other\":{},\"timeouts\":{},\"loss_pct\":{loss:.4},\"late\":{},\
\"mismatch\":{},\"trunc\":{},\"p50\":{:.3},\"p90\":{:.3},\"p99\":{:.3},\"p999\":{:.3},\"max\":{:.3},\
\"mean\":{:.3},\"verdict\":\"{verdict}\"}}",
        cfg.domains.len(),
        qt_names.join(","),
        cfg.random_sub,
        cfg.workers,
        cfg.inflight,
        cfg.qps,
        answered as f64 / window,
        t[C_OK],
        t[C_NODATA],
        t[C_NXDOMAIN],
        t[C_SERVFAIL],
        t[C_REFUSED],
        t[C_OTHER],
        t[C_TIMEOUT],
        t[C_LATE],
        t[C_MISMATCH],
        t[C_TRUNC],
        hist.pct(0.50),
        hist.pct(0.90),
        hist.pct(0.99),
        hist.pct(0.999),
        hist.max as f64 / 1000.0,
        hist.mean_ms(),
    );

    if reasons.is_empty() {
        println!("\n== verdict: PASS (loss within budget, no servfail, p99 within budget)");
        std::process::exit(0);
    } else {
        println!("\n== verdict: FAIL - {}", reasons.join("; "));
        std::process::exit(1);
    }
}
