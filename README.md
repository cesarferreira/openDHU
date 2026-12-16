<div align="center">
  <h1>openDHU</h1>
  <p><strong>A scriptable Android Auto head unit for your terminal, desktop and CI.</strong></p>
  <p>
    <a href="https://github.com/cesarferreira/openDHU/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/cesarferreira/openDHU/ci.yml?branch=main&amp;logo=github&amp;label=ci"></a>
    <a href="https://github.com/cesarferreira/openDHU/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/cesarferreira/openDHU"></a>
    <img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-green">
  </p>
  <img src="docs/images/tui.png" width="100%" alt="opendhu-tui showing the projected Android Auto screen in a terminal, above aa session status">
  <p>
    <a href="#install">Install</a> ·
    <a href="#quickstart">Quickstart</a> ·
    <a href="#test-android-auto-apps">Testing</a> ·
    <a href="#documentation">Docs</a>
  </p>
</div>

openDHU connects to a phone or an emulator and acts as the car. It shows the projected Android Auto screen
and gives you the same controls everywhere: a CLI, a desktop window, a terminal viewer, a browser tab and a
local HTTP API. Anything you can do by hand, a script or a coding agent can do too.

- **Use it as a head unit.** See the car screen and touch it with the mouse, without a car or Google's DHU.
- **Script it.** Tap, swipe, press car keys, switch video focus and take screenshots from the shell.
- **Capture it.** Record the car screen as MP4 and the car audio as WAV.
- **Hand it to an agent.** The built-in agent skill lets Claude Code, Codex, Cursor and others drive the screen.
- **Test with it.** Write YAML tests that tap, read, film and assert on the screen exactly as a driver sees it,
  and run them locally or in CI.

## Install

You need `adb` to connect a device. Install `ffmpeg` for desktop and terminal live viewing, browser fallback, screenshots, and recording.
Tests that read the screen also need `tesseract` with English data.

Each release has prebuilt binaries for macOS (Apple Silicon) and Linux (x86_64, arm64; glibc 2.35 or newer,
so Ubuntu 22.04+). One installer per binary puts it in `~/.cargo/bin`:

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/cesarferreira/openDHU/releases/latest/download/opendhu-cli-installer.sh | sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/cesarferreira/openDHU/releases/latest/download/opendhu-native-hu-installer.sh | sh
```

`opendhu-gui`, `opendhu-tui` and `opendhu-web` have installers with the same naming. The release page also
has the plain `.tar.xz` archives with `.sha256` files, for scripts and Docker images that pin a version.

To build from source instead, you need Rust 1.87+:

```bash
git clone https://github.com/cesarferreira/openDHU.git
cd openDHU
make install  # aa, opendhu-native-hu, opendhu-gui, opendhu-tui and opendhu-web into ~/.cargo/bin
aa doctor     # checks the environment, including Android Auto on each device
```

For a real phone, enable USB debugging, authorize the computer and finish Android Auto setup on it first.
Development apps need [head-unit credentials](docs/native-backend.md#debugging-knobs).

<a id="quickstart"></a>
## Quickstart

```bash
aa session start  # native head unit over USB (--serial SERIAL to pick a device)
aa gui            # live display with mouse input and session controls
aa tui            # the same in your terminal; starts a session if none is running
aa web            # the same in a browser tab; starts a session if none is running
aa tap 400 240
aa swipe 300 200 100 200 --duration-ms 400
aa key home
aa key rotate_right  # turn the dial: focus the next item (`aa key enter` presses it)
aa focus video off
aa screenshot screen.png
aa record clip.mp4 --seconds 10
aa audio recording.wav --seconds 10
aa session status --json
aa session restart  # stop and start again with the same settings
aa session stop
```

`aa tui` and `aa web` stop a session they started when you quit them, and leave one you started yourself
running. They warn at startup if FFmpeg is missing for terminal video or browser fallback. `aa session start` and Google's
DHU window can run without FFmpeg.

Touch, live view, audio and phone-confirmed video focus need the native backend. Use `aa session start --dhu` for
Google's DHU (install `extras;google;auto` with the Android SDK). `aa session start --reverse PORT` restores an ADB
tunnel after a USB reconnect. `aa --help` lists everything.

For a project-specific native display, set `session.resolution` in `opendhu.yaml`, or set `dhu.ini`
to a vehicle's DHU INI to project that car's exact screen (size, margins and dpi) in `aa tui`,
`aa web` and `aa gui`. Keep `test.resolution` separate so managed E2E suites run at a repeatable
size. `aa session start --dhu` runs Google's DHU with the same INI.
See [Configuration](docs/configuration.md).

### From your own code

The CLI is a thin client of a local [HTTP API](docs/api.md) with live events, so any language can start a
session, send input and read frames.

### From a coding agent

The skill is built into the binary. `aa skill install` writes it to `~/.claude/skills` and `~/.agents/skills`
(`--project` for the current repo, `--dir` for anywhere else, `--force` to replace a changed copy), so coding
agents learn to start a session, tap, swipe, press keys and take screenshots. `aa skill print` shows it.
Claude Code, Codex, Cursor, opencode and pi all find it there. Rerun it after upgrading `aa`.

## Test Android Auto apps

openDHU can run end-to-end tests for Android Auto apps, like Espresso for the car screen. A test sees only
what a driver would see.

```text
$ aa test sample --tui --record
Suite: android-sample/e2e/suite.yaml (3 tests)
Test: Favorite selected in Android Auto survives an app restart [2/3] · ~1m left
  PASS 1. launch the app on the car screen (8.4s)
  PASS 2. clear any saved favorite (3.2s)
  PASS 8. save Harbour Cafe as favorite (1.3s)
  PASS 10. restart the app (8.2s)
  PASS 11. favorite survived the restart (2.9s)
  Video: build/test-results/videos/02-favorite-selected-in-android-auto-survives-an-app-restart.mp4
PASS  3 tests · 1 suite
```

### Write a test

A test is a YAML file. Each step can carry an `as:` label, and the run prints that instead of the mechanics:

```yaml
name: Favorite survives an app restart
backend: native
requirements: [touchInput, screenshots]
steps:
  - action: app.open
    as: launch the app on the car screen
  - action: ui.tap
    as: open the places list
    text: Browse places
    timeout: 20s
  - action: ui.expect
    as: places list is showing
    text: Riverside Park
    timeout: 20s
  - action: screenshot
    as: capture the list
    path: screenshots/places.png
```

`ui.tap`, `ui.expect` and `ui.waitFor` find text by OCR on the projected frame, so a test only sees what a
driver would see. Other actions cover swipes, car keys, video focus, HTTP calls to local fixtures and status
assertions. See [Testing](docs/testing.md) for all of them.

### Run tests

A **suite** (see `opendhu.yaml`) builds and installs your APK, boots the emulator, starts your local services
and ADB tunnels, runs the tests and cleans up. Open `results.html` in the artifacts folder afterwards for steps,
screenshots, logs and videos. JSON and JUnit reports are written too.

#### Basics

```bash
aa test                            # every suite registered in opendhu.yaml
aa test sample                     # one suite, on its configured emulator
aa test sample --filter persist    # only tests whose name or file matches
aa test sample --list              # list tests; `aa test --list` lists suites
aa test -i                         # pick suites and tests from a checklist
aa test --validate                 # parse everything without touching a device
aa test examples/video-focus.yaml  # one test, against a session you started with `aa session start`
```

#### With recording

```bash
aa test sample --record          # film each test, keep the clips of the ones that failed
aa test sample --record all      # keep every clip
aa record clip.mp4 --seconds 10  # film a session you started yourself
```

Clips are MP4s in `videos/` next to the report, and `results.html` plays them under their test. They follow the
real pace of the run, since the phone only sends a frame when the picture changes. Needs ffmpeg with libx264
and the native backend.

#### Headless

```bash
aa test sample --headless  # no head-unit window
```

Without `--headless`, the head-unit window opens so you can watch. Use it on servers and in CI.

#### On a specific running device

```bash
aa test sample --serial emulator-5556  # run on this adb device instead of finding or booting the AVD
```

`--serial` skips the lookup of `environment.emulator` by AVD name and never boots an emulator. Use it when several
emulators share one AVD name, for example parallel shards of one snapshot, each behind its own adb server. The device
must be attached and in the `device` state; the run is otherwise the same as an emulator run (Android Auto check,
reverse tunnels, head-unit server). Two runs cannot lease the same serial at once. It cannot be combined with `--usb`.

#### On a USB phone

```bash
aa test sample --usb  # the one authorized USB phone instead of the emulator
aa test sample --usb --headless
```

Connect the phone, enable USB debugging, authorize the computer and finish Android Auto setup on it first.

`--usb` is never auto-detected: without it the emulator is used, even if a phone is plugged in. With it, exactly
one authorized USB phone is required (emulators and wireless ADB devices are ignored), and a missing, unauthorized
or second phone is an error. `aa test sample --validate --usb` checks the files without a phone.

After an app restart, a phone's Android Auto sometimes keeps showing its own "Waiting..." or "has encountered an
unexpected error" card instead of the app. When that card stays up for 10 seconds after `app.open` or
`app.restart`, a USB suite restarts the head-unit session once, restores its ADB tunnels and opens the app again;
the step detail says when this happened.

#### With the TUI

```bash
aa test sample --tui               # head unit and test progress together, in your terminal
aa test sample --tui --record all  # both, keeping every clip
```

Draws the head unit with kitty graphics, so it needs kitty, Ghostty or WezTerm and `opendhu-tui`
(`make install`). It replaces the head-unit window, so it can't be combined with `--headless`.

#### In the browser

```bash
aa test sample --web  # head unit and test progress together, in a browser tab
```

Opens `http://127.0.0.1:8766/` with the live picture next to the test log, and you can click the picture to
touch the phone. Progress still prints in the terminal as usual. Needs `opendhu-web` (`make install`). It replaces the head-unit window.

`aa web` and `aa test --web` decode H.264 directly in browsers with compatible WebCodecs support.
If decoding is unavailable or fails, the viewer switches to MJPEG automatically. Install `ffmpeg`
for that fallback; all fallback tabs share one decoder.

#### Without the animated progress

```bash
aa test sample --no-interactive  # plain line-by-line progress, for logs
aa test sample --json            # machine-readable output
```

## Android Auto on the emulator

Managed suites need Android Auto (Gearhead) on the device, and stop early with a hint if it is missing. In
order of preference:

1. **Create the AVD from a Google Play system image.** Android Auto is usually already there, and the Play
   Store can update it.
2. **Install an APK you trust:** `aa setup gearhead --apk auto.apk`. It also takes a directory of split APKs
   or an `.xapk`/`.apks` bundle.
3. **Let apkeep fetch a pinned build:**

   ```bash
   aa setup gearhead --download --version 17.9.664044 \
     --sha256 6415e1ed2a4caa8c8ec751e5896b896a5ba81d6a46d75e94a5381be14769fc94
   ```

   It needs [apkeep](https://github.com/EFForg/apkeep) and downloads from APKPure, so the checksum is what you
   trust: openDHU refuses to install a file that does not match. List versions with
   `apkeep -a com.google.android.projection.gearhead -d apk-pure -l`.

Nothing is downloaded or installed unless you run the command, and it does nothing if Android Auto is already
there (`--force` reinstalls).

## In CI

```yaml
- uses: actions/checkout@v4
- uses: cesarferreira/openDHU@main
  with:
    suite: sample
    record: failures
```

See [CI](docs/ci.md) for the inputs. Emulator runs are slow and use a lot of runner minutes, so run them on
demand or on a schedule, not on every push.

## Try the sample

The [Android sample](android-sample/README.md) is a small app with three Android Auto journeys:

```bash
make sample-build && aa test sample  # needs the Android SDK and JDK 17+
```

## How it works

```mermaid
flowchart RL
    subgraph clients["Clients"]
        cli["aa CLI"]
        tests["aa test<br/>YAML suites"]
        viewers["opendhu-gui<br/>opendhu-tui<br/>opendhu-web"]
        own["Your code<br/>or a coding agent"]
    end

    daemon["aa daemon<br/>HTTP API on 127.0.0.1<br/>owns the session"]

    subgraph backends["Head unit backends"]
        native["opendhu-native-hu<br/>native, default"]
        dhu["Google's DHU<br/>--dhu"]
    end

    phone["Phone or emulator<br/>running Android Auto"]
    ffmpeg["ffmpeg<br/>screenshots, live view, MP4"]

    cli & tests & viewers & own -- "HTTP + token" --> daemon
    daemon -- "JSON lines on stdin/stdout" --> native
    daemon -- "console commands" --> dhu
    native -- "Android Auto protocol<br/>USB or ADB TCP forward" --> phone
    dhu -- USB --> phone
    phone -- "H.264 video, audio" --> native
    daemon -. "H.264 frames" .-> ffmpeg
```

One daemon owns one head-unit session, and every client uses the same local HTTP API. The head unit runs as a
child process, so it exits when the daemon stops and never outlives it. See [Architecture](docs/architecture.md)
for the crates and a request step by step.

## Documentation

| | |
|---|---|
| [Testing](docs/testing.md) | YAML actions, suites, services, reports, video, and what a pass does and does not prove |
| [CI](docs/ci.md) | the GitHub Action: emulator, Android Auto, reports and videos as artifacts |
| [Releasing](docs/releasing.md) | `make tag`: pick patch, minor, or major, then tag; CI publishes the release with prebuilt binaries |
| [Docker](docs/docker.md) | a headless emulator and `aa` in a container on a Linux host with KVM |
| [Native backend](docs/native-backend.md) | credentials, resolution, transports and limits |
| [Desktop GUI](docs/gui.md) / [Terminal viewer](docs/tui.md) / [Browser viewer](docs/web.md) | the three viewers |
| [HTTP API](docs/api.md) | endpoints and live events |
| [Configuration](docs/configuration.md) | project `opendhu.yaml` and environment variables |
| [Architecture](docs/architecture.md) | how the crates fit together |
| [Vision](docs/vision.md) / [Feasibility](docs/feasibility.md) | why it exists, and what was proven first |

## Limits

Native USB sessions support one connected phone at a time. Car-button input is experimental, and wireless
Android Auto is unsupported. CI currently runs on Linux only; macOS is supported but not covered by CI.

## Development

Install `cargo-nextest` (`cargo install cargo-nextest --locked`) before running the local test targets.
CI installs it automatically and uses the same `make test` command.

```bash
make            # format check, clippy, build, tests and example validation; no hardware needed
make help       # every target
make tag       # ask patch, minor, or major (Enter keeps minor), then tag and push
make hw-native  # hardware checks against a real phone
```

## Licence

Apache-2.0. Vendored dependencies keep their licences:
[android-auto](vendor/android-auto/OPENDHU-PATCHES.md) (LGPL-3.0-or-later) and
[rustls-webpki](vendor/rustls-webpki/OPENDHU-PATCHES.md) (ISC).
