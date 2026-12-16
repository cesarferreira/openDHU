mod audio_cmd;
mod config;
mod crash_monitor;
mod daemon_ctl;
mod device;
mod doctor;
mod gearhead;
mod output_path;
mod phone_setup;
mod picker;
mod recording;
mod reverse;
mod services;
mod session_backend;
mod skill;
mod suite;
mod suite_config;
mod suite_doctor;
mod test_cmd;
mod test_output;
mod test_selection;
mod timings;
mod viewer;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use opendhu_core::{Error, FocusState, OpStatus, Result, SessionState};
use opendhu_daemon::api::{
    BackendKind, InputResponse, OperationResponse, ScreenshotResponse, SessionStatus, StartRequest,
};
use opendhu_daemon::{ServeOptions, runtime};

#[derive(Parser, Debug)]
#[command(
    name = "aa",
    version,
    about = "openDHU - Programmable Android Auto head unit control"
)]
struct Cli {
    /// Print machine-readable JSON instead of text
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Start, stop, restart or inspect the Android Auto session
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },
    /// Open the desktop window
    Gui,
    /// Show the head unit in this terminal (needs kitty graphics: kitty, Ghostty, WezTerm)
    ///
    /// Live video from the native backend needs ffmpeg.
    /// Without a running session, starts one with these options and stops it when you quit.
    Tui {
        #[command(flatten)]
        start: StartArgs,
    },
    /// Show the head unit in a browser, served on 127.0.0.1
    ///
    /// Live video from the native backend needs ffmpeg.
    /// Without a running session, starts one with these options and stops it when you quit.
    Web {
        /// Port to serve on [default: 8766, or any free port if that is taken]
        #[arg(long)]
        port: Option<u16>,
        /// Print the address instead of opening the default browser
        #[arg(long)]
        no_open: bool,
        #[command(flatten)]
        start: StartArgs,
    },
    /// Change head unit focus
    Focus {
        #[command(subcommand)]
        kind: FocusKind,
    },
    /// Save a PNG of the projected display
    Screenshot {
        /// Output file, must end in .png
        #[arg(conflicts_with = "output")]
        path: Option<PathBuf>,
        /// Output file, must end in .png (same as the positional argument)
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,
    },
    /// Record what the phone plays through the car to a WAV file (native backend)
    ///
    /// The phone sends nothing while a channel is silent, so the file holds only the sound. The summary
    /// says how much arrived and how loud it was, which is also how to check audio without listening.
    Audio {
        /// The WAV file to write
        out: PathBuf,
        /// media (music, 48 kHz stereo), system (prompts, 16 kHz mono) or speech (assistant, 16 kHz mono)
        #[arg(long, default_value = "media", value_parser = parse_channel)]
        channel: opendhu_core::AudioChannel,
        /// How long to listen, in seconds
        #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..=3600))]
        seconds: u64,
    },
    /// Film the projected screen to an MP4 (native backend; needs ffmpeg with libx264)
    ///
    /// The clip follows what the phone sent: a screen that did not change takes no extra frames.
    Record {
        /// The MP4 file to write
        out: PathBuf,
        /// How long to film, in seconds
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=3600))]
        seconds: u64,
    },
    /// Touch a pixel of the projected screen (0,0 is the top left of a screenshot)
    Tap { x: u32, y: u32 },
    /// Press one of the car's buttons: home, back, up, down, left, right, enter, search, play_pause,
    /// next, previous, call, end_call, or turn the dial: rotate_left, rotate_right
    Key {
        #[arg(value_parser = parse_key)]
        key: opendhu_core::Key,
        /// Hold it for about a second, as a long press
        #[arg(long)]
        long: bool,
    },
    /// Drag from one pixel to another
    Swipe {
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        /// How long the drag takes, 50 to 10000
        #[arg(long, default_value_t = 300)]
        duration_ms: u64,
    },
    /// Run YAML suites or tests, including named project suites
    Test {
        /// Test files, directories, or registered suite names; omitted runs all project suites
        paths: Vec<PathBuf>,
        /// List registered suites, or tests within the selected paths, without starting devices
        #[arg(long)]
        list: bool,
        /// Report to write into the artifacts directory (repeatable; default: json and html)
        #[arg(long, value_enum)]
        report: Vec<test_cmd::ReportFormat>,
        /// Where reports, logs and screenshots go [default: ./build/test-results]
        #[arg(long)]
        artifacts_dir: Option<PathBuf>,
        /// Skip, instead of fail, tests whose required capabilities the backend lacks
        #[arg(long)]
        skip_unsupported: bool,
        /// Run a managed suite on the single connected USB phone instead of its emulator
        #[arg(long)]
        usb: bool,
        /// Run a managed suite on this already running device (emulator or phone) instead of
        /// finding or booting its `environment.emulator`; the suite's emulator is not started
        #[arg(long, conflicts_with = "usb")]
        serial: Option<String>,
        /// Validate suite and test files without starting a device or session
        #[arg(long)]
        validate: bool,
        /// Never change Android Auto settings on the emulator (first-run welcome, Unknown sources)
        #[arg(long)]
        no_phone_setup: bool,
        /// Show the native head-unit window (enabled by default; requires opendhu-gui)
        #[arg(long, conflicts_with = "headless")]
        show_head_unit: bool,
        /// Hide the head-unit window while running tests
        #[arg(long)]
        headless: bool,
        /// Show the head unit and the test progress in this terminal (kitty graphics; requires
        /// opendhu-tui)
        #[arg(long, conflicts_with_all = ["headless", "show_head_unit", "interactive"])]
        tui: bool,
        /// Show the head unit and the test progress in a browser, instead of the head-unit window
        /// (requires opendhu-web)
        #[arg(long, conflicts_with_all = ["tui", "show_head_unit"])]
        web: bool,
        /// Animate terminal progress (enabled by default)
        #[arg(long, conflicts_with = "no_interactive")]
        interactive: bool,
        /// Print ordinary live progress without animated spinners
        #[arg(long)]
        no_interactive: bool,
        /// List report files and per-test logs, and repeat full failure details
        #[arg(long, short = 'v')]
        verbose: bool,
        /// Run tests whose name or filename contains this text (case-insensitive)
        #[arg(long)]
        filter: Option<String>,
        /// Choose the suites and tests to run from a checklist in this terminal
        #[arg(short = 'i', long, conflicts_with_all = ["list", "validate", "tui"])]
        pick: bool,
        /// Film each test (native backend; needs ffmpeg). Clips go in `videos/` next to the report;
        /// `--record` keeps those of tests that did not pass, `--record all` keeps every one
        #[arg(long, value_enum, num_args = 0..=1, default_missing_value = "failures")]
        record: Option<recording::Mode>,
    },
    /// Check the environment without touching a running session
    Doctor {
        /// Suite name or YAML path to diagnose
        suite: Option<PathBuf>,
        /// Diagnose a USB phone instead of the suite emulator
        #[arg(long, requires = "suite")]
        usb: bool,
        #[arg(long, conflicts_with = "suite")]
        dhu_path: Option<PathBuf>,
    },
    /// Prepare a phone or emulator for Android Auto
    Setup {
        #[command(subcommand)]
        what: SetupKind,
    },
    /// Install or print the agent skill that teaches coding agents to drive `aa`
    Skill {
        #[command(subcommand)]
        action: SkillAction,
    },
    /// Run the openDHU daemon in the foreground
    ///
    /// It serves the HTTP API on 127.0.0.1 until stopped with Ctrl+C or SIGTERM, which also stops the
    /// session. `aa session start` starts a daemon by itself when none is running; this one stays up.
    Daemon {
        /// Port to listen on [default: 8765, or any free port if that is taken]
        #[arg(long)]
        port: Option<u16>,
        /// Exit when the session ends. `aa session start` sets this for the daemon it launches.
        #[arg(long, hide = true)]
        exit_when_idle: bool,
    },
}

#[derive(Subcommand, Debug)]
enum SessionAction {
    /// Start a session (native by default; the daemon keeps it running)
    Start(StartArgs),
    /// Stop the running session
    Stop,
    /// Show the running session
    Status,
    /// Stop the running session and start it again with the same settings
    Restart,
}

/// How to start a session: `aa session start`, and `aa tui` or `aa web` when none is running.
#[derive(clap::Args, Debug, Default, PartialEq)]
struct StartArgs {
    /// Head unit to run [default: native]
    #[arg(long, value_enum)]
    backend: Option<BackendArg>,
    /// Use Google's Desktop Head Unit instead of the native backend
    #[arg(long, conflicts_with = "backend")]
    dhu: bool,
    /// Path to the desktop-head-unit executable (dhu backend) [env: OPENDHU_DHU_PATH]
    #[arg(long)]
    dhu_path: Option<PathBuf>,
    /// Android device serial (default: the only authorized adb device)
    #[arg(long)]
    serial: Option<String>,
    /// Connect native backend to an existing loopback ADB forward (IP:port)
    #[arg(long)]
    native_tcp: Option<String>,
    /// Native projected resolution: 480p (800x480), 720p or 1080p [env: OPENDHU_NATIVE_RESOLUTION]
    #[arg(long, value_parser = ["480p", "720p", "1080p"], conflicts_with = "config")]
    resolution: Option<String>,
    /// DHU .ini configuration file. The native backend takes the car's screen from it: resolution,
    /// margins and dpi
    #[arg(long)]
    config: Option<PathBuf>,
    /// Run the DHU without its window
    #[arg(long)]
    headless: bool,
    /// Re-apply `adb reverse tcp:PORT tcp:PORT` after the phone attaches (repeatable). Starting
    /// a session re-enumerates the phone over USB, which drops existing tunnels.
    #[arg(long = "reverse", value_name = "PORT", value_parser = clap::value_parser!(u16).range(1..))]
    reverse: Vec<u16>,
}

#[derive(Subcommand, Debug)]
enum SkillAction {
    /// Write the skill to ~/.claude/skills and ~/.agents/skills (or --project, or --dir)
    Install {
        /// Install into ./.claude/skills and ./.agents/skills instead of the home directory
        #[arg(long, conflicts_with = "dir")]
        project: bool,
        /// Skills directory to install into (repeatable); replaces the defaults
        #[arg(long)]
        dir: Vec<PathBuf>,
        /// Replace an existing, different skill
        #[arg(long)]
        force: bool,
    },
    /// Print the skill (SKILL.md) to stdout
    Print,
}

#[derive(Subcommand, Debug)]
enum SetupKind {
    /// Install Android Auto (Gearhead) from an APK you supply, or one fetched by apkeep
    ///
    /// Nothing is downloaded unless --download is given, and then the version and its SHA-256 must be
    /// pinned. An emulator image with Google Play usually has Android Auto already.
    Gearhead {
        /// An .apk, a directory of split APKs, or an .xapk/.apks bundle
        #[arg(
            long,
            conflicts_with = "download",
            required_unless_present = "download"
        )]
        apk: Option<PathBuf>,
        /// Fetch Android Auto with apkeep (APKPure); needs --version and --sha256
        #[arg(long, requires_all = ["version", "sha256"])]
        download: bool,
        /// Version to download
        #[arg(long)]
        version: Option<String>,
        /// Expected SHA-256 of the downloaded file
        #[arg(long)]
        sha256: Option<String>,
        /// Android device serial (default: the only authorized adb device)
        #[arg(long)]
        serial: Option<String>,
        /// Install even if Android Auto is already present
        #[arg(long)]
        force: bool,
    },
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendArg {
    Dhu,
    Native,
}

impl From<BackendArg> for BackendKind {
    fn from(b: BackendArg) -> Self {
        match b {
            BackendArg::Dhu => Self::Dhu,
            BackendArg::Native => Self::Native,
        }
    }
}

#[derive(Subcommand, Debug)]
enum FocusKind {
    /// Take or release video focus
    Video { state: OnOff },
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum OnOff {
    On,
    Off,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}

/// Replace the launcher so the GUI owns its exit status and receives terminal signals directly.
fn launch_gui() -> Result<u8> {
    launch("opendhu-gui", "install-gui")
}

/// Show a running session in a viewer. Without one, start a session with `start`, run the viewer,
/// and stop that session when the viewer exits, so the viewer never leaves a phone session behind.
fn view(binary: &str, target: &str, args: &[String], start: StartArgs) -> Result<u8> {
    if let Some(session) = running_session() {
        if start != StartArgs::default() {
            eprintln!(
                "note: a session is already running, so the start options are ignored; \
                 `aa session stop` ends it"
            );
        }
        if session
            .details
            .is_some_and(|details| details.head_unit.backend == "native")
        {
            warn_missing_viewer_ffmpeg();
        }
        return launch_with(binary, target, args);
    }
    let program = viewer::sibling(binary);
    if !installed(&program) {
        return Err(missing_viewer(&program, target, "not found"));
    }
    let req = session_request(start)?;
    if req.backend == BackendKind::Native {
        warn_missing_viewer_ffmpeg();
    }
    eprintln!("No session is running; starting one. It stops when the viewer exits.");
    let started = start_session(&req)?.session_id;
    let result = run_viewer(&program, target, args);
    // Stop only the session started here: the viewer may have outlived it, or another took its place.
    if running_session().is_some_and(|s| s.session_id == started) {
        match daemon_ctl::connect().and_then(|c| c.stop()) {
            Ok(()) => eprintln!("Session stopped"),
            Err(e) => eprintln!("warning: cannot stop the session: {e}; run `aa session stop`"),
        }
    }
    result
}

fn warn_missing_viewer_ffmpeg() {
    if opendhu_native::find_ffmpeg().is_none() {
        eprintln!(
            "warning: ffmpeg not found; install it for terminal video and browser fallback (macOS: brew install ffmpeg)"
        );
    }
}

fn running_session() -> Option<SessionStatus> {
    daemon_ctl::connect().ok()?.status().ok()?.session
}

/// Run the viewer as a child and return its exit code. Ctrl+C reaches the viewer, which quits;
/// this process ignores it so it can still stop the session afterwards.
fn run_viewer(program: &std::path::Path, target: &str, args: &[String]) -> Result<u8> {
    use std::os::unix::process::ExitStatusExt;

    // A handler, unlike SIG_IGN, is reset by exec, so the viewer still gets the default action.
    let _ = ctrlc::set_handler(|| {});
    let status = std::process::Command::new(program)
        .args(args)
        .status()
        .map_err(|e| missing_viewer(program, target, &e.to_string()))?;
    Ok(match (status.code(), status.signal()) {
        (Some(code), _) => u8::try_from(code).unwrap_or(1),
        (None, Some(signal)) => u8::try_from(128 + signal).unwrap_or(1),
        (None, None) => 1,
    })
}

/// `program` as `Command` would find it: a path, or a name looked up on `PATH`.
fn installed(program: &std::path::Path) -> bool {
    if program.components().count() > 1 {
        return program.is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

fn missing_viewer(program: &std::path::Path, target: &str, why: &str) -> Error {
    Error::BackendUnavailable(format!(
        "cannot launch {}: {why}; install it with `make {target}`",
        program.display()
    ))
}

fn launch(binary: &str, target: &str) -> Result<u8> {
    launch_with(binary, target, &[])
}

fn launch_with(binary: &str, target: &str, args: &[String]) -> Result<u8> {
    use std::os::unix::process::CommandExt;

    let program = viewer::sibling(binary);
    let error = std::process::Command::new(&program).args(args).exec();
    Err(missing_viewer(&program, target, &error.to_string()))
}

/// Resolve CLI and config settings before handing the request to the daemon.
fn session_request(start: StartArgs) -> Result<StartRequest> {
    let StartArgs {
        backend,
        dhu,
        dhu_path,
        serial,
        native_tcp,
        resolution,
        config,
        headless,
        reverse,
    } = start;
    // Only commands that use settings read the file, so a typo in it never blocks `session stop` or `session status`.
    let cfg = config::load(&config::Locator::from_process(), &current_dir()?)?;
    let dhu_env_set = std::env::var_os("OPENDHU_DHU_PATH").is_some_and(|v| !v.is_empty());
    let cwd = current_dir()?;
    // The daemon's working directory is not ours, so paths are resolved here.
    let backend = config::first(
        if dhu { Some(BackendArg::Dhu) } else { backend },
        cfg.backend,
    )
    .unwrap_or(BackendArg::Native);
    // `dhu.*` settings in the config file are for the DHU only: they never reach another backend,
    // except `dhu.ini`, which gives the native head unit the car's screen. A flag given on the
    // command line still does, and the daemon then refuses it.
    let from_file = backend == BackendArg::Dhu;
    let mut ini = config.map(|p| output_path::absolute(&p, &cwd));
    let native_resolution = if backend == BackendArg::Native {
        let explicit = config::first(
            resolution,
            std::env::var("OPENDHU_NATIVE_RESOLUTION")
                .ok()
                .filter(|value| !value.is_empty()),
        );
        let screen = native_screen(explicit, ini, &cfg);
        if let Some(warning) = &screen.warning {
            eprintln!("warning: {warning}");
        }
        ini = screen.ini;
        screen.resolution
    } else {
        if resolution.is_some() {
            return Err(Error::InvalidArgs(
                "`--resolution` belongs to the native backend".into(),
            ));
        }
        None
    };
    Ok(StartRequest {
        backend: backend.into(),
        native_tcp,
        native_resolution,
        serial: config::first(serial, cfg.serial.clone()),
        dhu_path: config::dhu_path(
            dhu_path.map(|p| output_path::absolute(&p, &cwd)),
            cfg.dhu_path.clone().filter(|_| from_file),
            dhu_env_set || !from_file,
        ),
        config: config::first(ini, cfg.dhu_ini.clone().filter(|_| from_file)),
        headless: headless || (from_file && cfg.headless),
        reverse: if reverse.is_empty() {
            cfg.reverse.clone()
        } else {
            reverse
        },
    })
}

/// Where a native session's screen comes from.
#[derive(Debug, PartialEq)]
struct NativeScreen {
    resolution: Option<String>,
    ini: Option<PathBuf>,
    warning: Option<String>,
}

/// A resolution asked for explicitly (`--resolution` or `OPENDHU_NATIVE_RESOLUTION`) or an `.ini`
/// given with `--config` wins. Otherwise the config file's `dhu.ini` wins over its
/// `session.resolution`, since it describes the car; that `session.resolution` is then ignored
/// with a warning.
fn native_screen(
    explicit: Option<String>,
    flag_ini: Option<PathBuf>,
    cfg: &config::Config,
) -> NativeScreen {
    if explicit.is_some() || flag_ini.is_some() {
        return NativeScreen {
            resolution: explicit,
            ini: flag_ini,
            warning: None,
        };
    }
    match (&cfg.dhu_ini, &cfg.session_resolution) {
        (Some(ini), ignored) => NativeScreen {
            resolution: None,
            ini: Some(ini.clone()),
            warning: ignored.as_ref().map(|r| {
                format!(
                    "dhu.ini ({}) sets the screen; session.resolution ({r}) is ignored",
                    ini.display()
                )
            }),
        },
        (None, resolution) => NativeScreen {
            resolution: resolution.clone(),
            ini: None,
            warning: None,
        },
    }
}

/// Start a session through the daemon, starting the daemon first if none answers.
fn start_session(req: &StartRequest) -> Result<SessionStatus> {
    expect_session(daemon_ctl::ensure()?.start(req)?.session)
}

fn setup_gearhead(
    apk: Option<PathBuf>,
    download: bool,
    version: Option<String>,
    sha256: Option<String>,
    serial: Option<String>,
    force: bool,
    json: bool,
) -> Result<u8> {
    let adb = suite::adb_program();
    let serial = match serial {
        Some(serial) => serial,
        None => {
            let listing =
                device::command(&adb, &["devices", "-l"], std::time::Duration::from_secs(20))?;
            let ready: Vec<_> = opendhu_dhu::adb::parse_devices(&listing)
                .into_iter()
                .filter(|d| d.state == "device")
                .collect();
            match ready.as_slice() {
                [one] => one.serial.clone(),
                [] => {
                    return Err(Error::DeviceDisconnected(
                        "no authorized adb device; start an emulator or pass --serial".into(),
                    ));
                }
                _ => {
                    return Err(Error::InvalidArgs(
                        "several adb devices attached; pass --serial".into(),
                    ));
                }
            }
        }
    };
    let say = |message: &str| {
        if !json {
            println!("{message}");
        }
    };
    if !force && gearhead::is_installed(&adb, &serial)? {
        say(&format!(
            "Android Auto is already installed on {serial}; pass --force to reinstall"
        ));
        if json {
            println!("{{\"serial\":\"{serial}\",\"installed\":false,\"alreadyPresent\":true}}");
        }
        return Ok(0);
    }
    let scratch = std::env::temp_dir().join(format!("opendhu-gearhead-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).map_err(|e| Error::Other(e.to_string()))?;
    let result = (|| {
        let source = if download {
            let (version, sha256) = (
                version.expect("clap requires it"),
                sha256.expect("clap requires it"),
            );
            say(&format!(
                "Downloading Android Auto {version} with apkeep..."
            ));
            gearhead::download(&version, &sha256, &scratch)?
        } else {
            apk.expect("clap requires it")
        };
        say(&format!("Installing {} on {serial}...", source.display()));
        gearhead::install(&adb, &serial, &source, &scratch)
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    let files = result?;
    say(&format!(
        "Installed Android Auto ({files} file(s)) on {serial}"
    ));
    if json {
        println!("{{\"serial\":\"{serial}\",\"installed\":true,\"files\":{files}}}");
    }
    Ok(0)
}

fn run(cli: Cli) -> Result<u8> {
    let json = cli.json;
    // Only commands that use settings read the file, so a typo in it never blocks `session stop` or `session status`.
    let load = || config::load(&config::Locator::from_process(), &current_dir()?);
    let dhu_env_set = std::env::var_os("OPENDHU_DHU_PATH").is_some_and(|v| !v.is_empty());
    match cli.command {
        Command::Gui => launch_gui(),
        Command::Tui { start } => view("opendhu-tui", "install-tui", &[], start),
        Command::Web {
            port,
            no_open,
            start,
        } => {
            let mut args = Vec::new();
            if let Some(port) = port {
                args.extend(["--port".to_string(), port.to_string()]);
            }
            if !no_open {
                args.push("--open".to_string());
            }
            view("opendhu-web", "install-web", &args, start)
        }
        Command::Session {
            action: SessionAction::Start(start),
        } => {
            print_session(&start_session(&session_request(start)?)?, json);
            Ok(0)
        }
        Command::Session {
            action: SessionAction::Stop,
        } => {
            daemon_ctl::connect()?.stop()?;
            println!(
                "{}",
                if json {
                    "{\"stopped\":true}"
                } else {
                    "Session stopped"
                }
            );
            Ok(0)
        }
        Command::Session {
            action: SessionAction::Status,
        } => {
            let status = daemon_ctl::connect()?.status()?;
            print_session(&expect_session(status.session)?, json);
            Ok(0)
        }
        Command::Session {
            action: SessionAction::Restart,
        } => {
            let status = daemon_ctl::connect()?.restart()?;
            print_session(&expect_session(status.session)?, json);
            Ok(0)
        }
        Command::Focus {
            kind: FocusKind::Video { state },
        } => {
            let r = daemon_ctl::connect()?.focus_video(matches!(state, OnOff::On))?;
            print_focus(&r, json);
            Ok(status_exit_code(r.result.status))
        }
        Command::Screenshot { path, output } => {
            let raw = path.or(output).ok_or_else(|| {
                Error::InvalidArgs("give an output path: `aa screenshot out.png`".into())
            })?;
            let abs = output_path::resolve_png(&raw, &current_dir()?)?;
            print_screenshot(&daemon_ctl::connect()?.screenshot(&abs)?, json);
            Ok(0)
        }
        Command::Audio {
            out,
            channel,
            seconds,
        } => {
            let out = output_path::absolute(&out, &current_dir()?);
            let s = audio_cmd::record(channel, seconds, &out)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&s).expect("serializes"));
            } else if s.bytes == 0 {
                println!(
                    "No {} audio arrived in {:.0} s: the phone was silent on that channel. Wrote {}",
                    channel, s.wall_seconds, s.path
                );
            } else {
                println!(
                    "Recorded {:.1} s of {} audio in {:.0} s ({} bytes, peak {:.2}, rms {:.3}): {}",
                    s.audio_seconds, channel, s.wall_seconds, s.bytes, s.peak, s.rms, s.path
                );
            }
            Ok(0)
        }
        Command::Record { out, seconds } => {
            let out = output_path::absolute(&out, &current_dir()?);
            if !out
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
            {
                return Err(Error::InvalidArgs(format!(
                    "output path {} must end in .mp4",
                    out.display()
                )));
            }
            let ffmpeg = opendhu_native::find_ffmpeg().ok_or_else(|| {
                Error::BackendUnavailable("ffmpeg not found; install it to record".into())
            })?;
            let path = recording::record(&daemon_ctl::connect()?, &ffmpeg, &out, seconds)?;
            if json {
                println!("{}", serde_json::json!({"path": path, "seconds": seconds}));
            } else {
                println!("Recorded {seconds} s of the car screen: {}", path.display());
            }
            Ok(0)
        }
        Command::Tap { x, y } => {
            let r = daemon_ctl::connect()?.tap(x, y)?;
            print_input(&r, json);
            Ok(status_exit_code(r.result.status))
        }
        Command::Key { key, long } => {
            let r = daemon_ctl::connect()?.key(key, long)?;
            print_input(&r, json);
            Ok(status_exit_code(r.result.status))
        }
        Command::Swipe {
            x1,
            y1,
            x2,
            y2,
            duration_ms,
        } => {
            let r = daemon_ctl::connect()?.swipe(
                (x1, y1),
                (x2, y2),
                std::time::Duration::from_millis(duration_ms),
            )?;
            print_input(&r, json);
            Ok(status_exit_code(r.result.status))
        }
        Command::Test {
            paths,
            list,
            report,
            artifacts_dir,
            skip_unsupported,
            usb,
            serial,
            validate,
            no_phone_setup,
            show_head_unit,
            headless,
            tui,
            web,
            interactive,
            no_interactive,
            verbose,
            filter,
            pick,
            record,
        } => {
            let cfg = load()?;
            if pick && json {
                return Err(Error::InvalidArgs(
                    "-i draws on the terminal and cannot be combined with --json".into(),
                ));
            }
            let only = if pick {
                match test_cmd::pick_tests(&paths, filter.as_deref())? {
                    Some(only) => Some(only),
                    None => return Ok(0),
                }
            } else {
                None
            };
            if tui && json {
                return Err(Error::InvalidArgs(
                    "--tui draws on the terminal and cannot be combined with --json".into(),
                ));
            }
            let output = std::sync::Arc::new(test_output::Output::new(
                json,
                !tui && (interactive || !no_interactive),
            ));
            // Kept for the whole run: it ends the viewer's feed and waits for it to close on drop.
            let _tui = if tui && !list && !validate {
                Some(viewer::TuiViewer::start(
                    None,
                    std::sync::Arc::clone(&output),
                )?)
            } else {
                None
            };
            let _web = if web && !list && !validate {
                Some(viewer::WebViewer::start(
                    None,
                    std::sync::Arc::clone(&output),
                )?)
            } else {
                None
            };
            let shown = std::sync::Arc::clone(&output);
            let result = test_cmd::run(test_cmd::Options {
                paths,
                list,
                batch: false,
                verbose,
                report: if report.is_empty() {
                    cfg.report.clone()
                } else {
                    report
                },
                artifacts_dir: config::first(artifacts_dir, cfg.artifacts_dir.clone()),
                skip_unsupported: skip_unsupported || cfg.skip_unsupported,
                test_resolution: cfg.test_resolution.clone().unwrap_or_else(|| "480p".into()),
                show_head_unit: !tui && !web && (show_head_unit || !headless),
                output,
                filter,
                only,
                usb,
                serial,
                validate,
                phone_setup: !no_phone_setup,
                record,
                cancel: None,
                app: None,
                runtime_dir: None,
                json,
                position: Default::default(),
            });
            // Without this the viewer shows an empty log until it is closed and the error is printed.
            if let Err(e) = &result
                && (_tui.is_some() || _web.is_some())
            {
                shown.show_in_viewer(&format!("ERROR {e}"));
            }
            result
        }
        Command::Doctor {
            dhu_path,
            suite,
            usb,
        } => {
            let checks = if let Some(target) = suite {
                let paths = test_selection::resolve(vec![target])?;
                let mut checks = suite_doctor::run(&paths[0], usb)?;
                if let Err(e) = load() {
                    checks.insert(0, doctor::config_error(&e));
                }
                checks
            } else {
                match load() {
                    Ok(cfg) => {
                        let dhu = config::dhu_path(dhu_path, cfg.dhu_path.clone(), dhu_env_set);
                        doctor::run(dhu, &cfg.sources)
                    }
                    Err(e) => {
                        let mut checks = vec![doctor::config_error(&e)];
                        checks.extend(doctor::run(dhu_path, &[]).into_iter().skip(1));
                        checks
                    }
                }
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&checks).expect("serializes")
                );
            } else {
                for c in &checks {
                    let tag = match c.level {
                        doctor::Level::Ok => "ok  ",
                        doctor::Level::Warn => "warn",
                        doctor::Level::Fail => "FAIL",
                        doctor::Level::Info => "info",
                    };
                    println!("{tag}  {:<15} {}", c.name, c.detail);
                }
            }
            Ok(if doctor::has_failures(&checks) { 3 } else { 0 })
        }
        Command::Setup {
            what:
                SetupKind::Gearhead {
                    apk,
                    download,
                    version,
                    sha256,
                    serial,
                    force,
                },
        } => setup_gearhead(apk, download, version, sha256, serial, force, json),
        Command::Skill { action } => match action {
            SkillAction::Print => {
                print!("{}", skill::SKILL);
                Ok(0)
            }
            SkillAction::Install {
                project,
                dir,
                force,
            } => {
                let roots = if dir.is_empty() {
                    skill::default_roots(project, &current_dir()?)?
                } else {
                    dir
                };
                let done = skill::install(&roots, force)?;
                if json {
                    let items: Vec<_> = done
                        .iter()
                        .map(|(p, s)| serde_json::json!({"path": p, "status": s}))
                        .collect();
                    println!(
                        "{}",
                        serde_json::json!({ "skill": "opendhu", "files": items })
                    );
                } else {
                    for (p, s) in &done {
                        println!("{s}  {}", p.display());
                    }
                }
                Ok(0)
            }
        },
        Command::Daemon {
            port,
            exit_when_idle,
        } => {
            let cfg = load()?;
            opendhu_daemon::run(ServeOptions {
                runtime_dir: runtime::runtime_dir()?,
                port: config::first(port, cfg.port),
                exit_when_idle,
                idle_grace: None,
            })?;
            Ok(0)
        }
    }
}

fn parse_channel(s: &str) -> std::result::Result<opendhu_core::AudioChannel, String> {
    s.parse()
}

fn parse_key(s: &str) -> std::result::Result<opendhu_core::Key, String> {
    s.parse()
}

fn current_dir() -> Result<PathBuf> {
    std::env::current_dir().map_err(|e| Error::Other(format!("cannot read current directory: {e}")))
}

/// `None` means the daemon is up but has no session. That is the same "no session" condition
/// (exit code 3) as no daemon at all.
fn expect_session(s: Option<SessionStatus>) -> Result<SessionStatus> {
    s.ok_or_else(|| {
        Error::BackendUnavailable(
            "no openDHU session is running; start one with `aa session start`".into(),
        )
    })
}

fn status_exit_code(s: OpStatus) -> u8 {
    match s {
        OpStatus::Accepted | OpStatus::Acknowledged | OpStatus::Observed => 0,
        OpStatus::Failed => 1,
        OpStatus::Unsupported => 5,
        OpStatus::TimedOut => 6,
    }
}

fn focus_word(s: FocusState) -> &'static str {
    match s {
        FocusState::On => "on",
        FocusState::Off => "off",
        FocusState::Unknown => "unknown",
    }
}

fn print_focus(resp: &OperationResponse, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(resp).expect("serializes")
        );
        return;
    }
    let r = &resp.result;
    match r.status {
        OpStatus::Accepted | OpStatus::Acknowledged | OpStatus::Observed => {
            let verdict = if r.status == OpStatus::Observed {
                "confirmed by the phone"
            } else {
                "command accepted"
            };
            println!("Video focus {} {verdict}", focus_word(r.requested));
            match resp.backend {
                BackendKind::Dhu => println!(
                    "  DHU reports:     {} (DHU console readback, not a phone acknowledgement)",
                    focus_word(r.backend_reported)
                ),
                BackendKind::Native => println!(
                    "  Head unit sent:  {} (our own message, not a phone acknowledgement)",
                    focus_word(r.backend_reported)
                ),
            }
            println!("  Phone confirmed: {}", focus_word(r.observed));
            if r.status == OpStatus::Observed {
                for l in &r.evidence {
                    println!("  {l}");
                }
            }
        }
        other => {
            eprintln!(
                "Video focus {} command {}",
                focus_word(r.requested),
                match other {
                    OpStatus::TimedOut => "not confirmed by the phone in time".to_string(),
                    o => format!("{o:?}"),
                }
            );
            for l in &r.evidence {
                eprintln!("  {l}");
            }
        }
    }
}

fn print_input(resp: &InputResponse, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(resp).expect("serializes")
        );
        return;
    }
    // Each backend's evidence already says the phone does not acknowledge the input.
    println!("Sent");
    for l in &resp.result.evidence {
        println!("  {l}");
    }
}

fn print_screenshot(resp: &ScreenshotResponse, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(resp).expect("serializes")
        );
    } else {
        let r = &resp.result;
        println!(
            "Screenshot saved: {} ({}x{})",
            r.path.display(),
            r.width,
            r.height
        );
    }
}

fn print_session(s: &SessionStatus, json: bool) {
    if json {
        println!("{}", serde_json::to_string_pretty(s).expect("serializes"));
        return;
    }
    println!("openDHU {}\n", env!("CARGO_PKG_VERSION"));
    let Some(d) = &s.details else {
        println!("State:        {:?}", s.phase);
        println!("Session:      {}", s.session_id);
        return;
    };
    let h = &d.head_unit;
    let v = &h.video_focus;
    let serial = h.serial.as_deref().unwrap_or("unknown");
    println!(
        "Backend:      {} ({}, build {})",
        h.backend,
        h.backend_version.as_deref().unwrap_or("unknown version"),
        h.backend_build.as_deref().unwrap_or("unknown")
    );
    if h.backend == "native" {
        println!(
            "Certificate:  {}",
            h.certificate_source.as_deref().unwrap_or("unknown")
        );
        if let (Some(w), Some(ht)) = (h.screen_width, h.screen_height) {
            println!("Screen:       {w}x{ht}");
        }
    }
    let state = match h.state {
        SessionState::Running => "running",
    };
    println!("State:        {state}");
    println!("Transport:    {} (serial {serial})", d.transport);
    println!(
        "Video focus:  requested {}; {} {}; phone confirmed {}",
        focus_word(v.requested),
        if h.backend == "native" {
            "head unit sent"
        } else {
            "DHU reports"
        },
        focus_word(v.backend_reported),
        focus_word(v.observed)
    );
    for t in &d.tunnels {
        let again = match t.reapplied {
            0 => String::new(),
            n => format!(", re-applied {n}x"),
        };
        println!(
            "Tunnel:       adb reverse tcp:{} ({:?}{again})",
            t.port, t.state
        );
    }
    println!(
        "Session:      {} (daemon pid {}, dhu pid {})",
        s.session_id, d.daemon_pid, d.dhu_pid
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(ini: Option<&str>, resolution: Option<&str>) -> config::Config {
        config::Config {
            dhu_ini: ini.map(PathBuf::from),
            session_resolution: resolution.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn the_config_files_ini_sets_a_native_screen_over_its_resolution_and_says_so() {
        let screen = native_screen(None, None, &cfg(Some("/p/mach_e.ini"), Some("480p")));
        assert_eq!(screen.ini, Some(PathBuf::from("/p/mach_e.ini")));
        assert_eq!(screen.resolution, None);
        assert!(
            screen
                .warning
                .unwrap()
                .contains("session.resolution (480p) is ignored")
        );

        let quiet = native_screen(None, None, &cfg(Some("/p/mach_e.ini"), None));
        assert_eq!(quiet.warning, None);
    }

    #[test]
    fn an_explicit_resolution_or_ini_wins_over_the_config_file() {
        let file = cfg(Some("/p/mach_e.ini"), Some("480p"));
        assert_eq!(
            native_screen(Some("720p".into()), None, &file),
            NativeScreen {
                resolution: Some("720p".into()),
                ini: None,
                warning: None,
            }
        );
        assert_eq!(
            native_screen(None, Some("/p/arya.ini".into()), &file),
            NativeScreen {
                resolution: None,
                ini: Some("/p/arya.ini".into()),
                warning: None,
            }
        );
        assert_eq!(
            native_screen(None, None, &cfg(None, Some("1080p"))).resolution,
            Some("1080p".into())
        );
    }
}
