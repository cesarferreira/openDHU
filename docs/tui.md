# Terminal viewer (`aa tui`)

`opendhu-tui` shows the head unit in your terminal. It draws the live picture with the
[kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/), so it needs a terminal that
supports it: kitty, Ghostty or WezTerm. Like the desktop window ([gui.md](gui.md)) it uses the HTTP API in
[api.md](api.md), and the video is decoded with `ffmpeg`.

```bash
aa tui                           # after make install-tui
aa tui --serial emulator-5554    # pick the device for the session it starts
cargo run -p opendhu-tui         # from a checkout
aa test e2e/production.yaml --tui  # with the test progress underneath; see testing.md
```

`aa tui` finds `opendhu-tui` next to the CLI or on `PATH`.

If a session is running, `aa tui` shows it and leaves it running when you quit. If none is running, it starts
one first, with the same options and `opendhu.yaml` settings as `aa session start` (`--serial`, `--dhu`,
`--resolution`, `--reverse` and the rest), and stops that session when you quit. Start options given while a
session is already running are ignored, with a note.

## Embedding a dashboard

A launcher can start `opendhu-tui --dashboard` directly **after** starting a session.
Use inherited terminal stdin/stdout and a duplex Unix socket on fd 3. The viewer
renders the video, handles mouse input and resize, and leaves the session running
on detach. Probe `opendhu-tui --dashboard-version` with stdin closed: it prints `1`.

Send UTF-8 lines of `field<TAB>value`. Fields are `title` (header), `status` (divider),
`hints` (footer, space-separated key and label pairs such as `r Reload  m Mock`), `log` (append one line), `panel` (tab-separated rows replacing the log;
empty restores it) and `keys` (characters to return to the launcher, one per line).
In panels, uppercase headings and bracketed digits such as [1] are highlighted without changing their width.
The viewer reserves `f` for fullscreen, `l` for expanding the pane, `s`/`S` for screenshots
and `q` for detach. Closing the socket also exits the viewer. Standalone
`aa tui` keeps its usual controls.

### Optional host rendering

For custom styling, keep sending the normal fields as a fallback. Send `surface<TAB>1`
on fd 3 to request viewport updates. Older viewers ignore this field. A supporting
viewer responds with tab-separated `viewport`, columns, pane rows, scroll offset,
projected screen size and current notification. A zero-height pane means fullscreen.

Respond with `paint`, columns, header, divider, footer and one field per pane row,
all tab-separated on one line. Provide cell-clipped rows, not an entire terminal
frame. Only numeric ANSI SGR styling is accepted. The viewer rejects cursor moves,
OSC and graphics commands and ignores frames with stale dimensions. The viewer
retains exclusive control of the video area, touch mapping and keyboard input.

To use the spacer above the footer as an instrument strip, request `surface<TAB>2`.
The last viewport field after the notification confirms the negotiated version.
For version 2 only, append one extra row to `paint` when the pane is visible.
The viewer sends `fps<TAB>number` once per second for actual video writes, excluding
unchanged frames. Older viewers may send no version or ignore the request; keep
the plain dashboard fields as a fallback.

## Controls

| Input | Action |
| --- | --- |
| Click | Tap |
| Drag | Swipe, taking as long as you held the button |
| Wheel | Scroll |
| `Esc` or `b` | Back |
| `h` | Home |
| `[`, `]` | Turn the rotary dial: focus the previous or next item |
| Arrows | Nudge focus to the next area of the screen in that direction (it does not step between items) |
| `Enter` | Press the focused item |
| `s` | Search |
| Space | Play/pause |
| `n`, `p` | Next, previous track |
| `c`, `e` | Call, end call |
| `f` | Toggle video focus |
| `S` | Save a screenshot as `aa-screenshot-<time>.png` in the current directory |
| `q` or Ctrl-C | Quit |

The mouse is mapped to phone pixels exactly when the terminal reports pixel positions, and to the middle
of the clicked cell otherwise (the header says `pixel mouse` or `cell mouse`).

## Over SSH

Every picture crosses the network, so when `SSH_CONNECTION` or `SSH_TTY` is set the viewer sends frames at
most 640 pixels wide and 10 times a second. Locally it uses 960 pixels and about 30 a second. Set
`OPENDHU_TUI_REMOTE=1` or `0` to force the choice, for example inside a multiplexer that hides SSH.

The viewer skips identical pictures and sends only the changed horizontal bands for small updates.
For larger changes it sends a full picture. Encoding runs in the background; when it falls behind,
the next update uses the newest frame rather than replaying a queue.

On Linux the viewer checks whether the local terminal can read Kitty shared memory. If so, it sends
pixels through `/dev/shm` instead of encoding them as terminal text. Other terminals and remote links
use inline zlib-compressed graphics. `OPENDHU_TUI_REMOTE=1` also disables the shared-memory probe.

## Troubleshooting

- **No picture, header works:** the terminal is not showing kitty graphics. Run `aa tui` directly in the
  terminal app, not inside tmux or another multiplexer, unless it passes graphics through.
- **Header says `no session`:** start one with `aa session start`. With `aa test --tui` the viewer follows the
  session of the test that is running, so it stays empty while a suite boots its emulator.
- **Picture lags:** use a release build (`make install-tui`); a debug build encodes frames slowly.
