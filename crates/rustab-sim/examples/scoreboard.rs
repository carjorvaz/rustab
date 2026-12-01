use rustab_cli::{
    write_tab_listings_json, write_tab_listings_tsv, BrowserSocket, RpcTransport, TabListing,
    UnixRpcTransport,
};
use rustab_mediator::{
    session_epoch_for_pid, ClientConnId, MediatorAction, MediatorConfig, MediatorCore,
    MediatorEvent, SimTime, MAX_PENDING_REQUESTS,
};
use rustab_protocol::{
    encode_frame, encode_json, read_frame_buffered, BrowserKind, FrameDecoder, FramingMode,
    MediatorPid, RpcCall, RpcRequest, RpcResponse, SocketDescriptor, TabId, TabInfo, WindowId,
    CHROME_EXTENSION_ID, MAX_EXTENSION_WRITE_LEN, MAX_IPC_MESSAGE_LEN, SOCKET_DIR_ENV,
};
use rustab_sim::{
    encode_orion_short_frame, SimBrowserModel, SimBrowserSpec, SimTabSpec, SimWindowSpec,
};
use serde::Serialize;
use std::hint::black_box;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TAB_COUNT: usize = 10_000;
const RPC_COUNT: usize = 10_000;
const LIVE_CALLS: usize = 50;
const LIVE_WARMUP_CALLS: usize = 3;
const CHUNK_LEN: usize = 8192;

#[derive(Debug, Serialize)]
struct ThroughputMetric {
    name: String,
    items: usize,
    iterations: usize,
    payload_bytes: usize,
    avg_ms: f64,
    mb_per_sec: f64,
}

#[derive(Debug, Serialize)]
struct OpsMetric {
    name: String,
    ops: usize,
    total_ms: f64,
    ops_per_sec: f64,
}

#[derive(Debug, Serialize)]
struct LatencyMetric {
    name: String,
    calls: usize,
    min_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
    mean_ms: f64,
}

#[derive(Debug, Serialize)]
struct ScoreboardSummary {
    profile: &'static str,
    framing: Vec<ThroughputMetric>,
    mediator: OpsMetric,
    cli_formatting: Vec<ThroughputMetric>,
    live_latency: Vec<LatencyMetric>,
}

struct ShortTempDir {
    path: PathBuf,
}

impl ShortTempDir {
    fn new(tag: &str) -> Self {
        let pid = std::process::id();
        let base = std::env::temp_dir();
        for seq in 0u64..4096 {
            let candidate = base.join(format!("rb-{tag}-{pid}-{seq}"));
            match std::fs::create_dir(&candidate) {
                Ok(()) => return Self { path: candidate },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create temp dir {}: {error}", candidate.display()),
            }
        }
        panic!("could not allocate temp directory for scoreboard");
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ShortTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct BenchMediator {
    child: Option<Child>,
    pid: MediatorPid,
    sock_path: PathBuf,
    stub_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<String>>,
}

impl BenchMediator {
    fn spawn(sock_dir: &Path, home_dir: &Path, model: SimBrowserModel) -> Self {
        let mediator_bin = workspace_bin("rustab-mediator");
        let chrome_origin = format!("chrome-extension://{CHROME_EXTENSION_ID}/");
        let mut child = Command::new(&mediator_bin)
            .arg(chrome_origin)
            .env(SOCKET_DIR_ENV, sock_dir)
            .env("HOME", home_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn rustab-mediator for scoreboard");

        let pid = MediatorPid::new(child.id()).expect("non-zero mediator pid");
        let sock_path = sock_dir.join(
            SocketDescriptor {
                browser: BrowserKind::Chrome,
                pid,
            }
            .filename(),
        );

        let mut child_stdin = child.stdin.take().expect("piped stdin");
        let child_stdout = child.stdout.take().expect("piped stdout");
        let mut child_stderr = child.stderr.take().expect("piped stderr");

        let stub_thread = thread::spawn(move || {
            let mut model = model;
            let mut reader = BufReader::new(child_stdout);
            while let Ok(request_bytes) =
                read_frame_buffered(&mut reader, FramingMode::Strict, MAX_EXTENSION_WRITE_LEN)
            {
                let Some(reply_bytes) = model.handle_raw_bytes(&request_bytes) else {
                    continue;
                };
                let framed = encode_frame(&reply_bytes, MAX_IPC_MESSAGE_LEN)
                    .expect("encode benchmark browser reply");
                if child_stdin.write_all(&framed).is_err() || child_stdin.flush().is_err() {
                    break;
                }
            }
        });

        let stderr_thread = thread::spawn(move || {
            let mut text = String::new();
            let _ = child_stderr.read_to_string(&mut text);
            text
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if sock_path.exists() {
                return Self {
                    child: Some(child),
                    pid,
                    sock_path,
                    stub_thread: Some(stub_thread),
                    stderr_thread: Some(stderr_thread),
                };
            }
            if let Some(status) = child.try_wait().expect("try_wait mediator") {
                let stderr = stderr_thread.join().unwrap_or_default();
                panic!("rustab-mediator exited early ({status}):\n{stderr}");
            }
            thread::sleep(Duration::from_millis(5));
        }

        let _ = child.kill();
        let _ = child.wait();
        let stderr = stderr_thread.join().unwrap_or_default();
        panic!(
            "timed out waiting for {}; stderr:\n{stderr}",
            sock_path.display()
        );
    }

    fn browser_socket(&self) -> BrowserSocket {
        BrowserSocket {
            browser: BrowserKind::Chrome,
            pid: self.pid,
            path: self.sock_path.clone(),
        }
    }
}

impl Drop for BenchMediator {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            unsafe {
                let _ = libc::kill(self.pid.get() as libc::pid_t, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut exited = false;
            while Instant::now() < deadline {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    exited = true;
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            if !exited {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        if let Some(handle) = self.stub_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

fn workspace_bin(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe available");
    let exe_dir = exe.parent().expect("current_exe has parent dir");
    let profile_dir = exe_dir
        .parent()
        .filter(|_| {
            matches!(
                exe_dir.file_name().and_then(|part| part.to_str()),
                Some("deps" | "examples")
            )
        })
        .unwrap_or(exe_dir);
    let candidate = profile_dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        candidate.is_file(),
        "missing compiled workspace binary {}; run `cargo build --release --workspace --bins` first",
        candidate.display()
    );
    candidate
}

fn build_deterministic_tabs(count: usize, include_multibyte: bool) -> Vec<TabInfo> {
    let mut tabs = Vec::with_capacity(count);
    for idx in 0..count {
        let window_id = WindowId(10 + (idx % 20) as u64);
        let title = if include_multibyte {
            format!("Tab #{idx:05} — 日本語 🚀 Workspace Project {idx}")
        } else {
            format!("Tab #{idx:05} - Rustab Benchmark Project Page {idx}")
        };
        tabs.push(TabInfo {
            id: TabId(1000 + idx as u64),
            title,
            url: format!(
                "https://bench.example.test/window/{}/tab/{idx:05}",
                window_id.0
            ),
            active: idx % 500 == 0,
            window_id,
            index: (idx / 20) as i64,
            pinned: idx % 50 == 0,
        });
    }
    tabs
}

fn build_live_model(tab_count: usize) -> SimBrowserModel {
    let tabs: Vec<SimTabSpec> = (0..tab_count)
        .map(|idx| SimTabSpec {
            id: 100 + idx as u64,
            title: format!("Live Bench Tab {idx:02}"),
            url: format!("https://live.bench.test/tab/{idx:02}"),
            active: idx == 0,
            window_id: 10,
            index: idx,
            pinned: idx == 0,
            unmovable: false,
        })
        .collect();

    SimBrowserModel::from_spec(&SimBrowserSpec {
        windows: vec![SimWindowSpec {
            id: 10,
            focused: true,
            window_type: "normal".to_string(),
            state: "normal".to_string(),
            incognito: false,
            tabs,
        }],
        next_tab_id: 100 + tab_count as u64,
        clock_ms: 1_700_000_000_000,
    })
}

fn bench_frame_decoder_strict(tabs: &[TabInfo]) -> ThroughputMetric {
    let response = RpcResponse::ok(1, tabs.to_vec());
    let framed = encode_json(&response, MAX_IPC_MESSAGE_LEN).expect("encode strict 10k tabs");
    let payload_bytes = framed.len();

    for _ in 0..2 {
        let mut decoder = FrameDecoder::new(FramingMode::Strict, MAX_IPC_MESSAGE_LEN);
        let mut decoded = Vec::new();
        for chunk in framed.chunks(CHUNK_LEN) {
            decoded.extend(decoder.push(chunk).expect("warmup strict decode"));
        }
        assert_eq!(decoded.len(), 1);
        black_box(decoded);
    }

    let iterations = 20usize;
    let started = Instant::now();
    for _ in 0..iterations {
        let mut decoder = FrameDecoder::new(FramingMode::Strict, MAX_IPC_MESSAGE_LEN);
        let mut decoded_count = 0usize;
        for chunk in framed.chunks(CHUNK_LEN) {
            let frames = decoder.push(chunk).expect("strict decode");
            decoded_count += frames.len();
            black_box(frames);
        }
        assert_eq!(decoded_count, 1);
    }
    let elapsed = started.elapsed();
    let total_secs = elapsed.as_secs_f64();
    let avg_ms = (total_secs * 1000.0) / iterations as f64;
    let mb_per_sec = ((payload_bytes * iterations) as f64 / 1_000_000.0) / total_secs;

    ThroughputMetric {
        name: "FrameDecoder (Strict, 10k tabs)".to_string(),
        items: tabs.len(),
        iterations,
        payload_bytes,
        avg_ms,
        mb_per_sec,
    }
}

fn bench_frame_decoder_strict_coalesced() -> ThroughputMetric {
    let mut coalesced = Vec::with_capacity(RPC_COUNT * 48);
    for idx in 1..=RPC_COUNT as u64 {
        let req = RpcRequest::with_id(idx, RpcCall::ListTabs);
        let framed = encode_json(&req, MAX_IPC_MESSAGE_LEN).expect("encode coalesced frame");
        coalesced.extend_from_slice(&framed);
    }
    let payload_bytes = coalesced.len();

    for _ in 0..2 {
        let mut decoder = FrameDecoder::new(FramingMode::Strict, MAX_IPC_MESSAGE_LEN);
        let frames = decoder.push(&coalesced).expect("warmup coalesced decode");
        assert_eq!(frames.len(), RPC_COUNT);
        black_box(frames);
    }

    let iterations = 20usize;
    let started = Instant::now();
    for _ in 0..iterations {
        let mut decoder = FrameDecoder::new(FramingMode::Strict, MAX_IPC_MESSAGE_LEN);
        let frames = decoder.push(&coalesced).expect("coalesced decode");
        assert_eq!(frames.len(), RPC_COUNT);
        black_box(frames);
    }
    let elapsed = started.elapsed();
    let total_secs = elapsed.as_secs_f64();
    let avg_ms = (total_secs * 1000.0) / iterations as f64;
    let mb_per_sec = ((payload_bytes * iterations) as f64 / 1_000_000.0) / total_secs;

    ThroughputMetric {
        name: "FrameDecoder (Strict, 10k coalesced)".to_string(),
        items: RPC_COUNT,
        iterations,
        payload_bytes,
        avg_ms,
        mb_per_sec,
    }
}

fn bench_frame_decoder_orion(tabs: &[TabInfo]) -> ThroughputMetric {
    let response = RpcResponse::ok(1, tabs.to_vec());
    let raw_json = serde_json::to_vec(&response).expect("serialize orion 10k tabs");
    let framed = encode_orion_short_frame(&raw_json);
    let payload_bytes = framed.len();

    for _ in 0..2 {
        let mut decoder = FrameDecoder::new(FramingMode::OrionLenient, MAX_IPC_MESSAGE_LEN);
        let mut decoded = Vec::new();
        for chunk in framed.chunks(CHUNK_LEN) {
            decoded.extend(decoder.push(chunk).expect("warmup orion decode"));
        }
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].len(), raw_json.len());
        black_box(decoded);
    }

    let iterations = 10usize;
    let started = Instant::now();
    for _ in 0..iterations {
        let mut decoder = FrameDecoder::new(FramingMode::OrionLenient, MAX_IPC_MESSAGE_LEN);
        let mut decoded_count = 0usize;
        for chunk in framed.chunks(CHUNK_LEN) {
            let frames = decoder.push(chunk).expect("orion decode");
            decoded_count += frames.len();
            black_box(frames);
        }
        assert_eq!(decoded_count, 1);
    }
    let elapsed = started.elapsed();
    let total_secs = elapsed.as_secs_f64();
    let avg_ms = (total_secs * 1000.0) / iterations as f64;
    let mb_per_sec = ((payload_bytes * iterations) as f64 / 1_000_000.0) / total_secs;

    ThroughputMetric {
        name: "FrameDecoder (OrionLenient, 10k tabs)".to_string(),
        items: tabs.len(),
        iterations,
        payload_bytes,
        avg_ms,
        mb_per_sec,
    }
}

fn bench_encode_json(tabs: &[TabInfo]) -> ThroughputMetric {
    let response = RpcResponse::ok(1, tabs.to_vec());
    let sample = encode_json(&response, MAX_IPC_MESSAGE_LEN).expect("warmup encode_json");
    let payload_bytes = sample.len();
    black_box(sample);

    let iterations = 15usize;
    let started = Instant::now();
    for _ in 0..iterations {
        let encoded = encode_json(&response, MAX_IPC_MESSAGE_LEN).expect("encode_json");
        assert_eq!(encoded.len(), payload_bytes);
        black_box(encoded);
    }
    let elapsed = started.elapsed();
    let total_secs = elapsed.as_secs_f64();
    let avg_ms = (total_secs * 1000.0) / iterations as f64;
    let mb_per_sec = ((payload_bytes * iterations) as f64 / 1_000_000.0) / total_secs;

    ThroughputMetric {
        name: "encode_json (10k tabs)".to_string(),
        items: tabs.len(),
        iterations,
        payload_bytes,
        avg_ms,
        mb_per_sec,
    }
}

fn bench_mediator_core() -> OpsMetric {
    let pid = MediatorPid::new(4242).expect("valid pid");
    let epoch = session_epoch_for_pid(pid);
    let config = MediatorConfig {
        browser: BrowserKind::Chrome,
        request_timeout: Duration::from_secs(10),
        max_pending: MAX_PENDING_REQUESTS,
    };
    let mut core = MediatorCore::new(epoch, config);

    let client_req_bytes =
        serde_json::to_vec(&RpcRequest::new(RpcCall::ListTabs)).expect("serialize rpc req");
    let browser_replies: Vec<Vec<u8>> = (1..=RPC_COUNT as u64)
        .map(|seq| {
            let internal_id = epoch + seq;
            format!(r#"{{"id":{internal_id},"result":[]}}"#).into_bytes()
        })
        .collect();

    let started = Instant::now();
    for (idx, reply_payload) in browser_replies.into_iter().enumerate() {
        let conn_id = ClientConnId(idx as u64 + 1);
        let now = SimTime(idx as u64);
        let req_actions = core.handle_event(MediatorEvent::ClientRequest {
            conn_id,
            payload: client_req_bytes.clone(),
            now,
        });
        assert!(matches!(
            req_actions.as_slice(),
            [MediatorAction::SendToBrowser(_)]
        ));
        black_box(req_actions);

        let resp_actions = core.handle_event(MediatorEvent::BrowserMessage {
            payload: reply_payload,
            now,
        });
        assert_eq!(resp_actions.len(), 2);
        black_box(resp_actions);
    }
    let elapsed = started.elapsed();
    assert_eq!(core.pending_len(), 0);

    let total_secs = elapsed.as_secs_f64();
    let total_ms = total_secs * 1000.0;
    let ops_per_sec = RPC_COUNT as f64 / total_secs;

    OpsMetric {
        name: "MediatorCore (10k RPC round-trips)".to_string(),
        ops: RPC_COUNT,
        total_ms,
        ops_per_sec,
    }
}

fn bench_cli_formatting(tabs: &[TabInfo]) -> Vec<ThroughputMetric> {
    let socket = BrowserSocket {
        browser: BrowserKind::Chrome,
        pid: MediatorPid::new(4242).expect("valid pid"),
        path: PathBuf::from("/tmp/rustab-bench/chrome-4242.sock"),
    };
    let listings: Vec<TabListing> = tabs
        .iter()
        .cloned()
        .map(|tab| TabListing::new(&socket, tab))
        .collect();

    let mut tsv_buf = Vec::new();
    write_tab_listings_tsv(&mut tsv_buf, &listings).expect("warmup tsv");
    let tsv_bytes = tsv_buf.len();

    let tsv_iters = 20usize;
    let tsv_started = Instant::now();
    for _ in 0..tsv_iters {
        tsv_buf.clear();
        write_tab_listings_tsv(&mut tsv_buf, &listings).expect("write tsv");
        assert_eq!(tsv_buf.len(), tsv_bytes);
        black_box(tsv_buf.as_slice());
    }
    let tsv_secs = tsv_started.elapsed().as_secs_f64();

    let mut json_buf = Vec::new();
    write_tab_listings_json(&mut json_buf, &listings).expect("warmup json");
    let json_bytes = json_buf.len();

    let json_iters = 10usize;
    let json_started = Instant::now();
    for _ in 0..json_iters {
        json_buf.clear();
        write_tab_listings_json(&mut json_buf, &listings).expect("write json");
        assert_eq!(json_buf.len(), json_bytes);
        black_box(json_buf.as_slice());
    }
    let json_secs = json_started.elapsed().as_secs_f64();

    vec![
        ThroughputMetric {
            name: "rustab_cli TSV format (10k tabs)".to_string(),
            items: listings.len(),
            iterations: tsv_iters,
            payload_bytes: tsv_bytes,
            avg_ms: (tsv_secs * 1000.0) / tsv_iters as f64,
            mb_per_sec: ((tsv_bytes * tsv_iters) as f64 / 1_000_000.0) / tsv_secs,
        },
        ThroughputMetric {
            name: "rustab_cli JSON format (10k tabs)".to_string(),
            items: listings.len(),
            iterations: json_iters,
            payload_bytes: json_bytes,
            avg_ms: (json_secs * 1000.0) / json_iters as f64,
            mb_per_sec: ((json_bytes * json_iters) as f64 / 1_000_000.0) / json_secs,
        },
    ]
}

fn summarize_latencies(name: &str, mut samples_ms: Vec<f64>) -> LatencyMetric {
    assert!(!samples_ms.is_empty());
    samples_ms.sort_by(|left, right| left.total_cmp(right));
    let calls = samples_ms.len();
    let percentile = |pct: f64| -> f64 {
        let rank = ((pct / 100.0) * calls as f64).ceil() as usize;
        let idx = rank.saturating_sub(1).min(calls - 1);
        samples_ms[idx]
    };
    let sum: f64 = samples_ms.iter().sum();

    LatencyMetric {
        name: name.to_string(),
        calls,
        min_ms: samples_ms[0],
        p50_ms: percentile(50.0),
        p95_ms: percentile(95.0),
        p99_ms: percentile(99.0),
        max_ms: samples_ms[calls - 1],
        mean_ms: sum / calls as f64,
    }
}

fn bench_live_binaries() -> Vec<LatencyMetric> {
    let rustab_bin = workspace_bin("rustab");

    for _ in 0..LIVE_WARMUP_CALLS {
        let output = Command::new(&rustab_bin)
            .arg("--help")
            .stdin(Stdio::null())
            .output()
            .expect("warmup rustab --help");
        assert!(output.status.success());
    }

    let mut help_samples = Vec::with_capacity(LIVE_CALLS);
    for _ in 0..LIVE_CALLS {
        let started = Instant::now();
        let output = Command::new(&rustab_bin)
            .arg("--help")
            .stdin(Stdio::null())
            .output()
            .expect("run rustab --help");
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        assert!(output.status.success());
        black_box(output.stdout.len());
        help_samples.push(elapsed_ms);
    }

    let root = ShortTempDir::new("sc");
    let sock_dir = root.path().join("s");
    let home_dir = root.path().join("h");
    std::fs::create_dir(&home_dir).expect("create scoreboard home dir");
    let mediator = BenchMediator::spawn(&sock_dir, &home_dir, build_live_model(20));

    for _ in 0..LIVE_WARMUP_CALLS {
        let output = Command::new(&rustab_bin)
            .arg("list")
            .env(SOCKET_DIR_ENV, &sock_dir)
            .env("HOME", &home_dir)
            .stdin(Stdio::null())
            .output()
            .expect("warmup rustab list");
        assert!(output.status.success());
    }

    let mut cli_rtt_samples = Vec::with_capacity(LIVE_CALLS);
    for _ in 0..LIVE_CALLS {
        let started = Instant::now();
        let output = Command::new(&rustab_bin)
            .arg("list")
            .env(SOCKET_DIR_ENV, &sock_dir)
            .env("HOME", &home_dir)
            .stdin(Stdio::null())
            .output()
            .expect("run rustab list");
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        assert!(output.status.success());
        assert_eq!(output.stdout.iter().filter(|&&b| b == b'\n').count(), 20);
        cli_rtt_samples.push(elapsed_ms);
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .expect("build tokio runtime for socket rtt bench");
    let socket = mediator.browser_socket();
    let transport = UnixRpcTransport;
    let timeout = Duration::from_secs(5);

    let rpc_samples = runtime.block_on(async {
        for _ in 0..LIVE_WARMUP_CALLS {
            let reply = transport
                .send_raw(&socket, RpcRequest::new(RpcCall::ListTabs), timeout)
                .await
                .expect("warmup unix rpc");
            black_box(reply);
        }

        let mut samples = Vec::with_capacity(LIVE_CALLS);
        for _ in 0..LIVE_CALLS {
            let started = Instant::now();
            let reply = transport
                .send_raw(&socket, RpcRequest::new(RpcCall::ListTabs), timeout)
                .await
                .expect("unix rpc");
            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            assert!(!reply.is_empty());
            black_box(reply);
            samples.push(elapsed_ms);
        }
        samples
    });

    drop(mediator);

    vec![
        summarize_latencies("Live CLI cold-start (rustab --help)", help_samples),
        summarize_latencies("Live CLI Unix-socket RTT (rustab list)", cli_rtt_samples),
        summarize_latencies("Live Unix-socket RPC RTT (list_tabs)", rpc_samples),
    ]
}

fn print_table(summary: &ScoreboardSummary) {
    println!(
        "rustab Deterministic Performance Scoreboard ({})",
        summary.profile
    );
    println!();
    println!(
        "{:<42} {:>12} {:>14} {:>16}",
        "Throughput Benchmark", "Payload", "Avg (ms)", "Throughput"
    );
    println!("{}", "-".repeat(88));
    for metric in summary.framing.iter().chain(summary.cli_formatting.iter()) {
        println!(
            "{:<42} {:>9.2} MB {:>11.3} ms {:>11.2} MB/s",
            metric.name,
            metric.payload_bytes as f64 / 1_000_000.0,
            metric.avg_ms,
            metric.mb_per_sec
        );
    }
    println!(
        "{:<42} {:>9} op {:>11.3} ms {:>10.0} ops/s",
        summary.mediator.name,
        summary.mediator.ops,
        summary.mediator.total_ms,
        summary.mediator.ops_per_sec
    );
    println!();
    println!(
        "{:<42} {:>8} {:>10} {:>10} {:>10} {:>10}",
        "Live Latency Benchmark", "Calls", "p50 (ms)", "p95 (ms)", "p99 (ms)", "mean (ms)"
    );
    println!("{}", "-".repeat(94));
    for metric in &summary.live_latency {
        println!(
            "{:<42} {:>8} {:>10.3} {:>10.3} {:>10.3} {:>10.3}",
            metric.name, metric.calls, metric.p50_ms, metric.p95_ms, metric.p99_ms, metric.mean_ms
        );
    }
    println!();
    println!("JSON Summary:");
    println!(
        "{}",
        serde_json::to_string_pretty(summary).expect("serialize scoreboard summary")
    );
}

fn main() {
    let ascii_tabs = build_deterministic_tabs(TAB_COUNT, false);
    let orion_tabs = build_deterministic_tabs(TAB_COUNT, true);

    let framing = vec![
        bench_frame_decoder_strict(&ascii_tabs),
        bench_frame_decoder_strict_coalesced(),
        bench_frame_decoder_orion(&orion_tabs),
        bench_encode_json(&ascii_tabs),
    ];
    let mediator = bench_mediator_core();
    let cli_formatting = bench_cli_formatting(&ascii_tabs);
    let live_latency = bench_live_binaries();

    let summary = ScoreboardSummary {
        profile: if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        framing,
        mediator,
        cli_formatting,
        live_latency,
    };

    print_table(&summary);
}
