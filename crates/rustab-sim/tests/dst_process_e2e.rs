use rustab_mediator::session_epoch_for_pid;
use rustab_protocol::{
    encode_frame, is_pid_alive, prepare_socket_dir_at, read_frame_buffered, socket_dir_from_env,
    BrowserKind, FramingMode, MediatorPid, SocketDescriptor, CHROME_EXTENSION_ID,
    MAX_EXTENSION_WRITE_LEN, MAX_IPC_MESSAGE_LEN, SOCKET_DIR_ENV,
};
use rustab_sim::{
    encode_orion_short_frame, SimBrowserModel, SimBrowserSpec, SimTabSpec, SimWindowSpec,
};
use serde_json::{json, Value};
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

struct ShortTempDir {
    path: PathBuf,
}

impl ShortTempDir {
    fn new(tag: &str) -> Self {
        let pid = std::process::id();
        let base = std::env::temp_dir();
        for seq in 0u64..4096 {
            let candidate = base.join(format!("rt-{tag}-{pid}-{seq}"));
            match std::fs::create_dir(&candidate) {
                Ok(()) => return Self { path: candidate },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create temp dir {}: {error}", candidate.display()),
            }
        }
        panic!("could not allocate short temp directory for tag {tag}");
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

struct E2eEnv {
    _root: ShortTempDir,
    sock_dir: PathBuf,
    home_dir: PathBuf,
}

impl E2eEnv {
    fn new(tag: &str) -> Self {
        let root = ShortTempDir::new(tag);
        let sock_dir = root.path().join("s");
        let home_dir = root.path().join("h");
        std::fs::create_dir(&home_dir).expect("create isolated home dir");
        Self {
            _root: root,
            sock_dir,
            home_dir,
        }
    }

    fn root(&self) -> &Path {
        self._root.path()
    }

    fn sock_dir(&self) -> &Path {
        &self.sock_dir
    }

    fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    fn run_cli(&self, args: &[&str]) -> Output {
        self.spawn_cli(args)
            .wait_with_output()
            .expect("wait for rustab cli")
    }

    fn spawn_cli(&self, args: &[&str]) -> Child {
        let rustab_bin = workspace_bin("rustab");
        Command::new(rustab_bin)
            .args(args)
            .env(SOCKET_DIR_ENV, &self.sock_dir)
            .env("HOME", &self.home_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn rustab cli")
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
        "missing compiled workspace binary {}; run `cargo build --workspace --bins` first",
        candidate.display()
    );
    candidate
}

fn find_shell_binary() -> PathBuf {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for candidate_name in ["sh", "bash"] {
                let candidate = dir.join(candidate_name);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }
    PathBuf::from("/bin/sh")
}

#[derive(Clone)]
enum StubMode {
    Strict,
    OrionShortUtf8 { chunk_size: usize },
    InjectStaleBeforeFirst { stale_payload: Vec<u8> },
}

#[derive(Debug, Default)]
struct StubStats {
    requests_handled: usize,
    max_reply_bytes: usize,
}

struct LiveMediator {
    child: Option<Child>,
    mediator_pid: MediatorPid,
    sock_path: PathBuf,
    stub_thread: Option<JoinHandle<StubStats>>,
    stderr_thread: Option<JoinHandle<String>>,
}

impl LiveMediator {
    fn spawn_chrome(
        env: &E2eEnv,
        model: SimBrowserModel,
        mode: StubMode,
        observed_ids_tx: Option<mpsc::Sender<u64>>,
    ) -> Self {
        let mediator_bin = workspace_bin("rustab-mediator");
        let chrome_origin = format!("chrome-extension://{CHROME_EXTENSION_ID}/");
        let mut child = Command::new(&mediator_bin)
            .arg(chrome_origin)
            .env(SOCKET_DIR_ENV, env.sock_dir())
            .env("HOME", env.home_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn rustab-mediator");

        let mediator_pid = MediatorPid::new(child.id()).expect("non-zero child pid");
        let expected_sock = env.sock_dir().join(
            SocketDescriptor {
                browser: BrowserKind::Chrome,
                pid: mediator_pid,
            }
            .filename(),
        );

        let child_stdin = child.stdin.take().expect("piped stdin");
        let child_stdout = child.stdout.take().expect("piped stdout");
        let child_stderr = child.stderr.take().expect("piped stderr");

        let stub_thread =
            spawn_browser_stub(child_stdout, child_stdin, model, mode, observed_ids_tx);
        let stderr_thread = spawn_stderr_collector(child_stderr);

        wait_for_path(&expected_sock, &mut child, STARTUP_TIMEOUT);

        Self {
            child: Some(child),
            mediator_pid,
            sock_path: expected_sock,
            stub_thread: Some(stub_thread),
            stderr_thread: Some(stderr_thread),
        }
    }

    fn spawn_orion(
        env: &E2eEnv,
        model: SimBrowserModel,
        chunk_size: usize,
        observed_ids_tx: Option<mpsc::Sender<u64>>,
    ) -> Self {
        let shell_src = find_shell_binary();
        let orion_launcher = env.root().join("orion");
        std::fs::copy(&shell_src, &orion_launcher).unwrap_or_else(|error| {
            panic!(
                "failed to copy {} to {}: {error}",
                shell_src.display(),
                orion_launcher.display()
            )
        });
        std::fs::set_permissions(&orion_launcher, std::fs::Permissions::from_mode(0o755))
            .expect("chmod orion launcher");

        let mediator_bin = workspace_bin("rustab-mediator");
        let chrome_origin = format!("chrome-extension://{CHROME_EXTENSION_ID}/");
        let mut child = Command::new(&orion_launcher)
            .args(["-c", r#""$1" "$2"; rc=$?; exit $rc"#, "_"])
            .arg(&mediator_bin)
            .arg(chrome_origin)
            .env(SOCKET_DIR_ENV, env.sock_dir())
            .env("HOME", env.home_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn orion wrapper for rustab-mediator");

        let child_stdin = child.stdin.take().expect("piped stdin");
        let child_stdout = child.stdout.take().expect("piped stdout");
        let child_stderr = child.stderr.take().expect("piped stderr");

        let stub_thread = spawn_browser_stub(
            child_stdout,
            child_stdin,
            model,
            StubMode::OrionShortUtf8 { chunk_size },
            observed_ids_tx,
        );
        let stderr_thread = spawn_stderr_collector(child_stderr);

        let (mediator_pid, sock_path) = wait_for_browser_socket(
            env.sock_dir(),
            BrowserKind::Orion,
            &mut child,
            STARTUP_TIMEOUT,
        );

        Self {
            child: Some(child),
            mediator_pid,
            sock_path,
            stub_thread: Some(stub_thread),
            stderr_thread: Some(stderr_thread),
        }
    }

    fn pid(&self) -> MediatorPid {
        self.mediator_pid
    }

    fn sock_path(&self) -> &Path {
        &self.sock_path
    }

    fn shutdown_with_signal(
        &mut self,
        signal: libc::c_int,
        timeout: Duration,
    ) -> (ExitStatus, StubStats, String) {
        let mut child = self.child.take().expect("mediator still running");
        let rc = unsafe { libc::kill(self.mediator_pid.get() as libc::pid_t, signal) };
        assert_eq!(
            rc,
            0,
            "kill({}, {signal}) failed: {}",
            self.mediator_pid,
            std::io::Error::last_os_error()
        );

        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait().expect("try_wait mediator") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let stderr_text = self
                    .stderr_thread
                    .take()
                    .and_then(|handle| handle.join().ok())
                    .unwrap_or_default();
                panic!(
                    "mediator pid {} did not exit within {:?} after signal {signal}; stderr:\n{stderr_text}",
                    self.mediator_pid, timeout
                );
            }
            thread::sleep(POLL_INTERVAL);
        };

        let stats = self
            .stub_thread
            .take()
            .expect("stub thread present")
            .join()
            .expect("join stub thread");
        let stderr_text = self
            .stderr_thread
            .take()
            .expect("stderr thread present")
            .join()
            .expect("join stderr thread");
        (status, stats, stderr_text)
    }
}

impl Drop for LiveMediator {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            unsafe {
                let _ = libc::kill(self.mediator_pid.get() as libc::pid_t, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(1);
            let mut exited = false;
            while Instant::now() < deadline {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    exited = true;
                    break;
                }
                thread::sleep(POLL_INTERVAL);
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

fn spawn_stderr_collector(mut stderr: std::process::ChildStderr) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = String::new();
        let _ = stderr.read_to_string(&mut buf);
        buf
    })
}

fn spawn_browser_stub(
    child_stdout: std::process::ChildStdout,
    mut child_stdin: std::process::ChildStdin,
    mut model: SimBrowserModel,
    mode: StubMode,
    observed_ids_tx: Option<mpsc::Sender<u64>>,
) -> JoinHandle<StubStats> {
    thread::spawn(move || {
        let mut reader = BufReader::new(child_stdout);
        let mut stats = StubStats::default();
        let mut stale_sent = false;

        while let Ok(request_bytes) =
            read_frame_buffered(&mut reader, FramingMode::Strict, MAX_EXTENSION_WRITE_LEN)
        {
            if let Some(tx) = &observed_ids_tx {
                if let Ok(val) = serde_json::from_slice::<Value>(&request_bytes) {
                    if let Some(id) = val.get("id").and_then(Value::as_u64) {
                        let _ = tx.send(id);
                    }
                }
            }

            let Some(reply_bytes) = model.handle_raw_bytes(&request_bytes) else {
                continue;
            };
            stats.requests_handled += 1;
            stats.max_reply_bytes = stats.max_reply_bytes.max(reply_bytes.len());

            match &mode {
                StubMode::Strict => {
                    let framed = encode_frame(&reply_bytes, MAX_IPC_MESSAGE_LEN)
                        .expect("encode strict browser reply");
                    if child_stdin.write_all(&framed).is_err() || child_stdin.flush().is_err() {
                        break;
                    }
                }
                StubMode::OrionShortUtf8 { chunk_size } => {
                    let framed = encode_orion_short_frame(&reply_bytes);
                    let step = (*chunk_size).max(1);
                    let mut failed = false;
                    for chunk in framed.chunks(step) {
                        if child_stdin.write_all(chunk).is_err() || child_stdin.flush().is_err() {
                            failed = true;
                            break;
                        }
                    }
                    if failed {
                        break;
                    }
                }
                StubMode::InjectStaleBeforeFirst { stale_payload } => {
                    if !stale_sent {
                        stale_sent = true;
                        let stale_framed = encode_frame(stale_payload, MAX_IPC_MESSAGE_LEN)
                            .expect("encode stale reply");
                        if child_stdin.write_all(&stale_framed).is_err()
                            || child_stdin.flush().is_err()
                        {
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                    let framed = encode_frame(&reply_bytes, MAX_IPC_MESSAGE_LEN)
                        .expect("encode live browser reply");
                    if child_stdin.write_all(&framed).is_err() || child_stdin.flush().is_err() {
                        break;
                    }
                }
            }
        }

        stats
    })
}

fn wait_for_path(path: &Path, child: &mut Child, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        if let Some(status) = child.try_wait().expect("try_wait during startup") {
            panic!(
                "mediator exited prematurely with {status} before creating {}",
                path.display()
            );
        }
        thread::sleep(POLL_INTERVAL);
    }
    panic!("timed out waiting for socket {}", path.display());
}

fn wait_for_browser_socket(
    sock_dir: &Path,
    browser: BrowserKind,
    child: &mut Child,
    timeout: Duration,
) -> (MediatorPid, PathBuf) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(entries) = std::fs::read_dir(sock_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(name_str) = name.to_str() {
                    if let Some(desc) = SocketDescriptor::parse_filename(name_str) {
                        if desc.browser == browser {
                            return (desc.pid, entry.path());
                        }
                    }
                }
            }
        }
        if let Some(status) = child.try_wait().expect("try_wait during orion startup") {
            panic!(
                "orion mediator launcher exited prematurely with {status} before creating {browser} socket"
            );
        }
        thread::sleep(POLL_INTERVAL);
    }
    panic!(
        "timed out waiting for {browser} socket in {}",
        sock_dir.display()
    );
}

fn assert_cli_ok(output: &Output, label: &str) -> String {
    assert!(
        output.status.success(),
        "{label} failed ({})\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("cli stdout is utf-8")
}

fn parse_json_array(raw: &str, label: &str) -> Vec<Value> {
    let val: Value = serde_json::from_str(raw)
        .unwrap_or_else(|err| panic!("{label}: invalid JSON: {err}\n{raw}"));
    val.as_array()
        .unwrap_or_else(|| panic!("{label}: expected JSON array"))
        .clone()
}

fn sample_two_window_model() -> SimBrowserModel {
    SimBrowserModel::from_spec(&SimBrowserSpec {
        windows: vec![
            SimWindowSpec {
                id: 10,
                focused: true,
                window_type: "normal".to_string(),
                state: "normal".to_string(),
                incognito: false,
                tabs: vec![
                    SimTabSpec {
                        id: 100,
                        title: "Alpha\tTab\nLine\x1b[31m".to_string(),
                        url: "https://alpha.test/100".to_string(),
                        active: true,
                        window_id: 10,
                        index: 0,
                        pinned: true,
                        unmovable: false,
                    },
                    SimTabSpec {
                        id: 101,
                        title: "Beta Tab".to_string(),
                        url: "https://beta.test/101".to_string(),
                        active: false,
                        window_id: 10,
                        index: 1,
                        pinned: false,
                        unmovable: false,
                    },
                    SimTabSpec {
                        id: 102,
                        title: "Gamma Tab".to_string(),
                        url: "https://gamma.test/102".to_string(),
                        active: false,
                        window_id: 10,
                        index: 2,
                        pinned: false,
                        unmovable: false,
                    },
                ],
            },
            SimWindowSpec {
                id: 20,
                focused: false,
                window_type: "normal".to_string(),
                state: "maximized".to_string(),
                incognito: false,
                tabs: vec![
                    SimTabSpec {
                        id: 103,
                        title: "Delta Tab".to_string(),
                        url: "https://delta.test/103".to_string(),
                        active: true,
                        window_id: 20,
                        index: 0,
                        pinned: false,
                        unmovable: false,
                    },
                    SimTabSpec {
                        id: 104,
                        title: "Epsilon Tab".to_string(),
                        url: "https://epsilon.test/104".to_string(),
                        active: false,
                        window_id: 20,
                        index: 1,
                        pinned: false,
                        unmovable: false,
                    },
                ],
            },
        ],
        next_tab_id: 105,
        clock_ms: 1_700_000_000_000,
    })
}

fn find_dead_pid() -> MediatorPid {
    let rustab_bin = workspace_bin("rustab");
    let mut child = Command::new(rustab_bin)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn short-lived process for dead pid");
    let raw_pid = child.id();
    let status = child.wait().expect("wait for short-lived process");
    assert!(status.success());
    let candidate = MediatorPid::new(raw_pid).expect("non-zero pid");
    if !is_pid_alive(candidate) {
        return candidate;
    }
    for raw in 400_000u32..450_000u32 {
        let pid = MediatorPid::new(raw).expect("non-zero pid");
        if !is_pid_alive(pid) {
            return pid;
        }
    }
    panic!("could not find an unused dead pid");
}

#[test]
fn socket_dir_env_override_preserves_default_fallback() {
    let default_dir = socket_dir_from_env(None);
    assert_eq!(socket_dir_from_env(Some("")), default_dir);
    assert_eq!(socket_dir_from_env(Some("   \t ")), default_dir);
    assert_eq!(
        socket_dir_from_env(Some("/tmp/custom-rustab-dir")),
        PathBuf::from("/tmp/custom-rustab-dir")
    );
}

#[test]
fn real_socket_full_command_round_trip_and_permissions() {
    let env = E2eEnv::new("cmd");
    let mut mediator =
        LiveMediator::spawn_chrome(&env, sample_two_window_model(), StubMode::Strict, None);
    let pid = mediator.pid();

    let dir_mode = std::fs::metadata(env.sock_dir())
        .expect("sock_dir metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "socket directory must be 0700");

    let sock_mode = std::fs::metadata(mediator.sock_path())
        .expect("socket metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "socket file must be 0600");

    let clients_out = assert_cli_ok(&env.run_cli(&["clients"]), "clients");
    let client_lines: Vec<&str> = clients_out.lines().collect();
    assert_eq!(client_lines.len(), 1);
    assert_eq!(
        client_lines[0],
        format!("c\tchrome\t{pid}\t{}", mediator.sock_path().display())
    );

    let list_tsv = assert_cli_ok(&env.run_cli(&["list"]), "list");
    let tsv_lines: Vec<&str> = list_tsv.lines().collect();
    assert_eq!(tsv_lines.len(), 5);
    assert!(tsv_lines[0].starts_with(&format!("c.{pid}.100\t")));
    assert!(!tsv_lines[0].contains('\x1b'));
    assert_eq!(tsv_lines[0].split('\t').count(), 3);

    let list_json_raw = assert_cli_ok(&env.run_cli(&["list", "--format", "json"]), "list json");
    let list_json = parse_json_array(&list_json_raw, "list json");
    assert_eq!(list_json.len(), 5);
    assert_eq!(list_json[0]["id"], format!("c.{pid}.100"));
    assert_eq!(list_json[0]["browser"], "chrome");
    assert_eq!(list_json[0]["mediator_pid"], pid.get());
    assert_eq!(list_json[0]["window"], format!("c.{pid}.w.10"));
    assert_eq!(list_json[0]["window_id"], 10);
    assert_eq!(list_json[0]["active"], true);
    assert_eq!(list_json[0]["pinned"], true);

    let windows_tsv = assert_cli_ok(&env.run_cli(&["windows"]), "windows");
    let win_lines: Vec<&str> = windows_tsv.lines().collect();
    assert_eq!(win_lines.len(), 2);
    assert!(win_lines[0].starts_with(&format!("c.{pid}.w.10\t3\ttrue\t")));
    assert!(win_lines[1].starts_with(&format!("c.{pid}.w.20\t2\tfalse\t")));

    let open_out = assert_cli_ok(&env.run_cli(&["open", "https://opened.test/new"]), "open");
    let opened_id = open_out.trim();
    assert_eq!(opened_id, format!("c.{pid}.105"));

    let activate_id = format!("c.{pid}.101");
    assert_cli_ok(&env.run_cli(&["activate", &activate_id]), "activate");
    let after_activate = parse_json_array(
        &assert_cli_ok(
            &env.run_cli(&["list", "--format", "json"]),
            "list after activate",
        ),
        "list after activate",
    );
    assert_eq!(after_activate.len(), 6);
    let tab_101 = after_activate
        .iter()
        .find(|entry| entry["id"] == activate_id)
        .expect("tab 101 present");
    assert_eq!(tab_101["active"], true);

    let dest_window = format!("c.{pid}.w.20");
    let move_out = assert_cli_ok(
        &env.run_cli(&[
            "move",
            "--to-window",
            &dest_window,
            "--verify",
            &activate_id,
        ]),
        "move --to-window --verify",
    );
    assert!(move_out.contains("moved 1/1"), "move output: {move_out}");
    assert!(
        move_out.contains("verify: inventory 6 -> 6 (lost 0, gained 0)"),
        "move verify output: {move_out}"
    );
    let after_move = parse_json_array(
        &assert_cli_ok(
            &env.run_cli(&["list", "--format", "json"]),
            "list after move",
        ),
        "list after move",
    );
    let moved_101 = after_move
        .iter()
        .find(|entry| entry["id"] == activate_id)
        .expect("moved tab 101 present");
    assert_eq!(moved_101["window_id"], 20);

    let close_102 = format!("c.{pid}.102");
    let close_out = assert_cli_ok(&env.run_cli(&["close", &close_102, opened_id]), "close");
    assert_eq!(close_out.trim(), "closed 2/2");

    let after_close = parse_json_array(
        &assert_cli_ok(
            &env.run_cli(&["list", "--format", "json"]),
            "list after close",
        ),
        "list after close",
    );
    assert_eq!(after_close.len(), 4);
    assert!(after_close.iter().all(|entry| entry["id"] != close_102));
    assert!(after_close.iter().all(|entry| entry["id"] != opened_id));

    let doctor_out = assert_cli_ok(&env.run_cli(&["doctor"]), "doctor");
    assert!(
        doctor_out.contains("ok: socket directory is private:"),
        "doctor output:\n{doctor_out}"
    );
    assert!(
        doctor_out.contains("ok: 1 connected browser mediator(s)"),
        "doctor output:\n{doctor_out}"
    );
    assert!(
        doctor_out.contains("list_tabs returned 4 tab(s)"),
        "doctor output:\n{doctor_out}"
    );
    assert!(
        doctor_out.contains("list_windows returned 2 window(s)"),
        "doctor output:\n{doctor_out}"
    );
    assert!(
        doctor_out.contains("0 error(s)"),
        "doctor output:\n{doctor_out}"
    );

    let (status, stats, _) = mediator.shutdown_with_signal(libc::SIGTERM, SHUTDOWN_TIMEOUT);
    assert_eq!(status.code(), Some(0));
    assert!(stats.requests_handled >= 10);
    assert!(!mediator.sock_path().exists());
}

#[test]
fn real_socket_oversized_one_point_five_mib_list_tabs() {
    let env = E2eEnv::new("big");
    let padding = "x".repeat(3100);
    let tab_count = 500usize;
    let tabs: Vec<SimTabSpec> = (0..tab_count)
        .map(|idx| SimTabSpec {
            id: 1000 + idx as u64,
            title: format!("LargeTab-{idx:04}-{padding}"),
            url: format!("https://oversized.test/tab/{idx:04}"),
            active: idx == 0,
            window_id: 10,
            index: idx,
            pinned: idx % 10 == 0,
            unmovable: false,
        })
        .collect();

    let model = SimBrowserModel::from_spec(&SimBrowserSpec {
        windows: vec![SimWindowSpec {
            id: 10,
            focused: true,
            window_type: "normal".to_string(),
            state: "normal".to_string(),
            incognito: false,
            tabs,
        }],
        next_tab_id: 2000,
        clock_ms: 1_700_000_000_000,
    });

    let mut mediator = LiveMediator::spawn_chrome(&env, model, StubMode::Strict, None);

    let list_json_raw = assert_cli_ok(
        &env.run_cli(&["list", "--format", "json"]),
        "large list json",
    );
    assert!(
        list_json_raw.len() > 1_572_864,
        "expected >1.5 MiB JSON response, got {} bytes",
        list_json_raw.len()
    );
    let parsed = parse_json_array(&list_json_raw, "large list json");
    assert_eq!(parsed.len(), tab_count);
    assert_eq!(parsed[0]["url"], "https://oversized.test/tab/0000");
    assert_eq!(
        parsed[tab_count - 1]["url"],
        "https://oversized.test/tab/0499"
    );

    let list_tsv = assert_cli_ok(&env.run_cli(&["list"]), "large list tsv");
    assert_eq!(list_tsv.lines().count(), tab_count);

    let doctor_out = assert_cli_ok(&env.run_cli(&["doctor"]), "large doctor");
    assert!(
        doctor_out.contains("list_tabs returned 500 tab(s)"),
        "doctor output:\n{doctor_out}"
    );
    assert!(doctor_out.contains("0 error(s)"));

    let (status, stats, _) = mediator.shutdown_with_signal(libc::SIGTERM, SHUTDOWN_TIMEOUT);
    assert_eq!(status.code(), Some(0));
    assert!(
        stats.max_reply_bytes > 1_572_864,
        "expected raw browser reply >1.5 MiB, got {} bytes",
        stats.max_reply_bytes
    );
    assert!(stats.max_reply_bytes > MAX_EXTENSION_WRITE_LEN);
}

#[test]
fn real_socket_orion_short_utf8_lenient_framing_over_real_pipe() {
    let env = E2eEnv::new("or");
    let model = SimBrowserModel::from_spec(&SimBrowserSpec {
        windows: vec![SimWindowSpec {
            id: 77,
            focused: true,
            window_type: "normal".to_string(),
            state: "normal".to_string(),
            incognito: false,
            tabs: vec![
                SimTabSpec {
                    id: 701,
                    title: "日本語タブ 🚀 — café — Ελληνικά — 🎉🔥✨".to_string(),
                    url: "https://orion.test/日本語/🚀".to_string(),
                    active: true,
                    window_id: 77,
                    index: 0,
                    pinned: false,
                    unmovable: false,
                },
                SimTabSpec {
                    id: 702,
                    title: "Привет мир 🌍 — 한국어 탭".to_string(),
                    url: "https://orion.test/world/🌍".to_string(),
                    active: false,
                    window_id: 77,
                    index: 1,
                    pinned: true,
                    unmovable: false,
                },
            ],
        }],
        next_tab_id: 703,
        clock_ms: 1_700_000_000_000,
    });

    let mut mediator = LiveMediator::spawn_orion(&env, model, 17, None);
    let pid = mediator.pid();
    assert!(
        mediator
            .sock_path()
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("orion-")),
        "expected orion socket, got {}",
        mediator.sock_path().display()
    );

    let list_json_raw = assert_cli_ok(
        &env.run_cli(&["list", "--format", "json"]),
        "orion list json",
    );
    let tabs = parse_json_array(&list_json_raw, "orion list json");
    assert_eq!(tabs.len(), 2);
    assert_eq!(tabs[0]["browser"], "orion");
    assert_eq!(tabs[0]["id"], format!("or.{pid}.701"));
    assert_eq!(tabs[0]["title"], "日本語タブ 🚀 — café — Ελληνικά — 🎉🔥✨");
    assert_eq!(tabs[1]["title"], "Привет мир 🌍 — 한국어 탭");

    let windows_raw = assert_cli_ok(
        &env.run_cli(&["windows", "--format", "json"]),
        "orion windows json",
    );
    let windows = parse_json_array(&windows_raw, "orion windows json");
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0]["browser"], "orion");
    assert_eq!(
        windows[0]["active_tab_title"],
        "日本語タブ 🚀 — café — Ελληνικά — 🎉🔥✨"
    );

    let doctor_out = assert_cli_ok(&env.run_cli(&["doctor"]), "orion doctor");
    assert!(
        doctor_out.contains("list_tabs returned 2 tab(s)"),
        "doctor output:\n{doctor_out}"
    );
    assert!(
        doctor_out.contains("list_windows returned 1 window(s)"),
        "doctor output:\n{doctor_out}"
    );
    assert!(doctor_out.contains("0 error(s)"));

    let (status, stats, _) = mediator.shutdown_with_signal(libc::SIGTERM, SHUTDOWN_TIMEOUT);
    assert_eq!(status.code(), Some(0));
    assert!(stats.requests_handled >= 4);
    assert!(!mediator.sock_path().exists());
}

#[test]
fn real_socket_sigterm_and_sigint_clean_shutdown_with_open_stdin() {
    for (tag, signal) in [("term", libc::SIGTERM), ("int", libc::SIGINT)] {
        let env = E2eEnv::new(tag);
        let mut mediator =
            LiveMediator::spawn_chrome(&env, sample_two_window_model(), StubMode::Strict, None);
        let sock_path = mediator.sock_path().to_path_buf();
        assert!(sock_path.exists());

        assert_cli_ok(&env.run_cli(&["list"]), "warmup rpc before signal");

        let started = Instant::now();
        let (status, _, stderr_text) = mediator.shutdown_with_signal(signal, SHUTDOWN_TIMEOUT);
        let elapsed = started.elapsed();

        assert_eq!(
            status.code(),
            Some(0),
            "signal {signal} expected exit code 0, got {status}; stderr:\n{stderr_text}"
        );
        assert!(
            elapsed < SHUTDOWN_TIMEOUT,
            "signal {signal} shutdown took {elapsed:?}"
        );
        assert!(
            !sock_path.exists(),
            "socket {} should be removed after signal {signal}",
            sock_path.display()
        );
    }
}

#[test]
fn real_socket_stale_dead_pid_cleanup_on_startup() {
    let env = E2eEnv::new("stl");
    prepare_socket_dir_at(env.sock_dir()).expect("prepare sock_dir");

    let dead_pid = find_dead_pid();
    assert!(!is_pid_alive(dead_pid));

    let stale_chrome = env.sock_dir().join(
        SocketDescriptor {
            browser: BrowserKind::Chrome,
            pid: dead_pid,
        }
        .filename(),
    );
    let stale_firefox = env.sock_dir().join(
        SocketDescriptor {
            browser: BrowserKind::Firefox,
            pid: dead_pid,
        }
        .filename(),
    );
    std::fs::write(&stale_chrome, b"").expect("create stale chrome socket file");
    std::fs::write(&stale_firefox, b"").expect("create stale firefox socket file");
    assert!(stale_chrome.exists());
    assert!(stale_firefox.exists());

    let mut mediator =
        LiveMediator::spawn_chrome(&env, sample_two_window_model(), StubMode::Strict, None);
    let live_pid = mediator.pid();

    assert!(
        !stale_chrome.exists(),
        "stale chrome socket {} was not cleaned up",
        stale_chrome.display()
    );
    assert!(
        !stale_firefox.exists(),
        "stale firefox socket {} was not cleaned up",
        stale_firefox.display()
    );

    let clients_out = assert_cli_ok(&env.run_cli(&["clients"]), "clients after stale cleanup");
    let lines: Vec<&str> = clients_out.lines().collect();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains(&format!("\t{live_pid}\t")));

    let (status, _, _) = mediator.shutdown_with_signal(libc::SIGTERM, SHUTDOWN_TIMEOUT);
    assert_eq!(status.code(), Some(0));
}

#[test]
fn real_socket_concurrent_cli_fan_in_and_restart_epoch_isolation() {
    let env = E2eEnv::new("fan");
    let (ids1_tx, ids1_rx) = mpsc::channel::<u64>();
    let mut mediator1 = LiveMediator::spawn_chrome(
        &env,
        sample_two_window_model(),
        StubMode::Strict,
        Some(ids1_tx),
    );
    let pid1 = mediator1.pid();

    let commands: [&[&str]; 8] = [
        &["list", "--format", "json"],
        &["list"],
        &["windows", "--format", "json"],
        &["list", "--format", "json"],
        &["doctor"],
        &["windows"],
        &["list"],
        &["list", "--format", "json"],
    ];

    let children: Vec<(&[&str], Child)> = commands
        .iter()
        .map(|&args| (args, env.spawn_cli(args)))
        .collect();

    for (args, child) in children {
        let output = child.wait_with_output().expect("wait for concurrent cli");
        let label = format!("concurrent {}", args.join(" "));
        let stdout = assert_cli_ok(&output, &label);
        match args {
            ["list", "--format", "json"] => {
                assert_eq!(parse_json_array(&stdout, &label).len(), 5);
            }
            ["list"] => {
                assert_eq!(stdout.lines().count(), 5);
            }
            ["windows", "--format", "json"] => {
                assert_eq!(parse_json_array(&stdout, &label).len(), 2);
            }
            ["windows"] => {
                assert_eq!(stdout.lines().count(), 2);
            }
            ["doctor"] => {
                assert!(stdout.contains("list_tabs returned 5 tab(s)"));
                assert!(stdout.contains("list_windows returned 2 window(s)"));
                assert!(stdout.contains("0 error(s)"));
            }
            _ => unreachable!(),
        }
    }

    let first_epoch_id = ids1_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("observed internal request id from mediator 1");
    assert_eq!(first_epoch_id, session_epoch_for_pid(pid1) + 1);

    let (status1, _, _) = mediator1.shutdown_with_signal(libc::SIGTERM, SHUTDOWN_TIMEOUT);
    assert_eq!(status1.code(), Some(0));
    assert!(!mediator1.sock_path().exists());

    let stale_payload = serde_json::to_vec(&json!({
        "id": first_epoch_id,
        "result": [{
            "id": 999999,
            "title": "STALE-EPOCH-POISON",
            "url": "https://stale.invalid/poison",
            "active": true,
            "window_id": 99,
            "index": 0,
            "pinned": false
        }]
    }))
    .expect("serialize stale epoch reply");

    let fresh_model = SimBrowserModel::from_spec(&SimBrowserSpec {
        windows: vec![SimWindowSpec {
            id: 30,
            focused: true,
            window_type: "normal".to_string(),
            state: "normal".to_string(),
            incognito: false,
            tabs: vec![SimTabSpec {
                id: 300,
                title: "Fresh-Mediator-2".to_string(),
                url: "https://fresh.test/300".to_string(),
                active: true,
                window_id: 30,
                index: 0,
                pinned: false,
                unmovable: false,
            }],
        }],
        next_tab_id: 301,
        clock_ms: 1_700_000_000_000,
    });

    let (ids2_tx, ids2_rx) = mpsc::channel::<u64>();
    let mut mediator2 = LiveMediator::spawn_chrome(
        &env,
        fresh_model,
        StubMode::InjectStaleBeforeFirst { stale_payload },
        Some(ids2_tx),
    );
    let pid2 = mediator2.pid();
    assert_ne!(pid2, pid1, "restarted mediator must get a distinct pid");

    let list2_raw = assert_cli_ok(
        &env.run_cli(&["list", "--format", "json"]),
        "mediator 2 list json",
    );
    let second_epoch_id = ids2_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("observed internal request id from mediator 2");
    assert_ne!(second_epoch_id, first_epoch_id);
    assert_eq!(second_epoch_id, session_epoch_for_pid(pid2) + 1);

    assert!(
        !list2_raw.contains("STALE-EPOCH-POISON"),
        "stale epoch response leaked into restarted mediator: {list2_raw}"
    );
    let tabs2 = parse_json_array(&list2_raw, "mediator 2 list json");
    assert_eq!(tabs2.len(), 1);
    assert_eq!(tabs2[0]["id"], format!("c.{pid2}.300"));
    assert_eq!(tabs2[0]["title"], "Fresh-Mediator-2");

    let (status2, _, _) = mediator2.shutdown_with_signal(libc::SIGTERM, SHUTDOWN_TIMEOUT);
    assert_eq!(status2.code(), Some(0));
    assert!(!mediator2.sock_path().exists());
}
