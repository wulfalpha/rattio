# rattio

A vintage CRT/Nixie terminal internet radio receiver written in Rust with **Ratatui**, inspired by [pyode](https://github.com/wulfalpha/pyode).

## Highlights

- **Illuminated Glass-Tuner Faceplate (tmux-friendly):** The live audio visualiser lives directly inside the vintage glass tuning dial chrome—automatically morphing with terminal size:
  - **Large (`≥90×22`):** Edge-lit FM glass dial with spring-gliding glowing needle, live CRT oscilloscope / pre-volume RMS ribbon behind the needle, subtle CRT raster scanlines, and a 3-line Nixie tube readout (`VOL` / `CH` / `SLP`) with warm filament micro-flicker.
  - **Medium (`64–89` wide or `16–21` tall):** Marantz-style compact dial + recessed **EM84 Magic Eye** tuning tube.
  - **Tiny (`<64` wide or `<16` tall):** Pocket micro-dial + inline Now Playing ticker.
- **`.tcss` Theme Engine:** Ships two embedded true-black CRT themes—**`receiver`** (default, amber/Nixie orange) and **`shortwave`** (classic P31 phosphor green / EM84 glow)—plus custom `~/.config/rattio/themes/*.tcss` support, live preview picker (`T`), and `--export-theme`.
- **Pure-Rust Streaming & Native Recording:** Powered by **Symphonia** + custom ICY-tolerant HTTP/TLS streaming (handles legacy SHOUTcast v1 `ICY 200 OK`, inline `Icy-MetaInt` titles with mojibake repair, and MPEG-2/MPEG-4 ADTS live sync).
  - Pre-volume RMS & waveform taps keep meters alive while muted and flatline cleanly on dead air.
  - Bit-exact stream recording (`r` + `.cue` track sheet) and 24 MiB rolling-buffer single-track recording from the start of the song (`R`)—available on the native pure-Rust path.
  - Optional local **`mpv` IPC** backup backend via explicit `--backend mpv` or `backend = "mpv"` in `config.toml`.
- **`stations.toml` Library + Importers:** Atomic writes (`fsync` + rename), 2-second external-edit hot-reload with conflict protection, `$VISUAL`/`$EDITOR` round-trip (`e`), `--import-csv` (`pyode`-compatible), `--import-json`, and `--json` machine-readable output.
- **Discovery, History, MPRIS & Sleep Timer:** Built-in [radio-browser.info](https://www.radio-browser.info/) search & category browser (`/`) with live `Space` audition and UUID stale-URL auto-repair, append-only track history (`t`, `c` OSC 52 + clipboard), pure-Rust Linux **MPRIS** desktop media controls & volume slider (`--no-media-keys` to disable), and sleep timer (`z` / `--sleep`) with 30-second fade-out.

## Building & Running

No ALSA or D-Bus `-dev` headers are required on Linux (audio output loads `libpulse-simple.so.0` at runtime with `pw-play`/`paplay`/`aplay` fallback; macOS and Windows use `cpal`).

```bash
cargo build --release
cargo run
```

## CLI Examples

```bash
rattio                                  # Open the receiver TUI
rattio --theme shortwave                # Launch with classic phosphor green dial
rattio --station groove                 # Open playing the first matching station
rattio --import-csv ./stations.csv      # Import from pyode stations.csv
rattio --import-json ./stations.json    # Import stations from JSON
rattio --list [--json]                  # Print library (text or JSON)
rattio --history [--json]               # Print recently heard tracks
rattio --themes [--json]                # List built-in & custom .tcss themes
rattio --export-theme receiver          # Print starter .tcss to stdout
rattio --backend mpv                    # Opt in to local mpv JSON IPC backend
rattio --sleep 30                       # Start with a 30-minute sleep timer
rattio --no-media-keys                  # Disable MPRIS desktop media keys for this run
rattio --play <URL> --seconds 10 --silent  # Headless stream test harness
```

## Controls

| Key | Action |
|---|---|
| `↑` / `↓` (Vim: `k` / `j`) | Select previous / next station |
| `→` / `Enter` / `p` (Vim: `l`) | Tune & play selected station |
| `1` – `9` | Instant preset quick-tune |
| `Space` | Pause / resume (or retry failed stream) |
| `←` / `s` (Vim: `h`) | Stop playback |
| `Shift+↑` / `Shift+↓` (Vim: `K` / `J`) | Reorder station |
| `f` / `F` | Toggle favourite / filter favourites only |
| `d` / `u` | Remove station / undo last removal |
| `e` | Edit `stations.toml` in `$VISUAL` / `$EDITOR` |
| `/` | Browse & search `radio-browser.info` (`Space` auditions live) |
| `t` / `c` | Track history / copy current track title |
| `r` / `R` | Record stream (+ `.cue`) / record this track from start (native backend) |
| `z` | Sleep timer (`15 / 30 / 45 / 60 / 90m` → off, 30s fade-out) |
| `+` / `-` / `m` | Volume up / down / mute |
| `v` | Cycle tuner visualiser (`Auto` / `Wave` / `RMS` / `Eye` / `Off`) |
| `T` | Live-preview `.tcss` theme picker |
| `a` | Toggle CRT raster & dial animations |
| `?` / `q` | Help / power off and quit |

## License

[MIT](LICENSE)
