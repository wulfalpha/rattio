mod app;
mod audio;
mod browser;
mod keys;
mod library;
mod mpris;
mod sleep;
mod theme;
mod ui;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::Parser;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, apply_cli_visualiser_override};
use crate::audio::mpv_ipc::MpvIpcPlayer;
use crate::audio::native::NativePlayer;
use crate::audio::{PlayerBackend, PlayerState, PlayerStatus};
use crate::library::config::{BackendKind, Config, KeymapKind, VisualiserMode};
use crate::library::history::TrackHistory;
use crate::library::stations::StationLibrary;
use crate::theme::ThemeRegistry;

#[derive(Debug, Parser)]
#[command(
    name = "rattio",
    version,
    about = "Vintage CRT/Nixie terminal internet radio receiver"
)]
struct Cli {
    /// Path to stations.toml library file
    #[arg(long, value_name = "PATH")]
    stations: Option<PathBuf>,

    /// Open playing the first library station matching QUERY
    #[arg(long, value_name = "QUERY")]
    station: Option<String>,

    /// Import stations from a JSON file into stations.toml and exit
    #[arg(long = "import-json", value_name = "PATH")]
    import_json: Option<PathBuf>,

    /// Import stations from a CSV file (pyode-compatible) into stations.toml and exit
    #[arg(long = "import-csv", value_name = "PATH")]
    import_csv: Option<PathBuf>,

    /// Emit machine-readable JSON for --list, --themes, or --import-* commands
    #[arg(long)]
    json: bool,

    /// Print the station library and exit
    #[arg(long)]
    list: bool,

    /// Print recently heard tracks and exit
    #[arg(long)]
    history: bool,

    /// Start with a named .tcss theme (e.g. receiver, shortwave)
    #[arg(long, value_name = "NAME")]
    theme: Option<String>,

    /// List built-in and custom .tcss themes and exit
    #[arg(long)]
    themes: bool,

    /// Print a theme's .tcss source to stdout and exit
    #[arg(long = "export-theme", value_name = "NAME")]
    export_theme: Option<String>,

    /// Audio backend (native pure-Rust Symphonia default; mpv is explicit opt-in)
    #[arg(long, value_enum)]
    backend: Option<BackendKind>,

    /// Saved keyboard layout
    #[arg(long, value_enum)]
    keymap: Option<KeymapKind>,

    /// Starting volume (0-100)
    #[arg(long, value_name = "0-100")]
    volume: Option<u8>,

    /// Tuner visualiser mode
    #[arg(long, value_enum)]
    visualiser: Option<VisualiserMode>,

    /// Start with the tuner visualiser turned off
    #[arg(long = "no-visualiser", conflicts_with = "visualiser")]
    no_visualiser: bool,

    /// Enable CRT/dial animations
    #[arg(long, conflicts_with = "no_animations")]
    animations: bool,

    /// Disable CRT/dial animations
    #[arg(long = "no-animations")]
    no_animations: bool,

    /// Start with a sleep timer (in minutes) for this run
    #[arg(long, value_name = "MINUTES")]
    sleep: Option<u16>,

    /// Disable desktop MPRIS media controls for this run
    #[arg(long = "no-media-keys")]
    no_media_keys: bool,

    /// Headless stream test: play a URL directly without opening the TUI
    #[arg(long, value_name = "URL")]
    play: Option<String>,

    /// Display name fallback for headless --play
    #[arg(long, default_value = "")]
    name: String,

    /// Stop headless --play after N seconds (0 = until Ctrl+C)
    #[arg(long, default_value_t = 0.0)]
    seconds: f64,

    /// Decode without opening an audio device (for headless stream tests)
    #[arg(long)]
    silent: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    if let Some(v) = cli.volume
        && v > 100
    {
        eprintln!("error: --volume must be between 0 and 100");
        return ExitCode::from(2);
    }

    let themes = ThemeRegistry::load(None);

    if let Some(export_name) = cli.export_theme.as_deref() {
        return match themes.get(export_name) {
            Some(entry) => {
                print!("{}", entry.theme.raw_tcss);
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("Unknown theme '{export_name}'. Run `rattio --themes` to list themes.");
                ExitCode::FAILURE
            }
        };
    }

    if cli.themes {
        return print_themes(&themes, cli.json);
    }

    if cli.history {
        return print_history(cli.json);
    }

    let config_path = Config::default_path();
    let mut config = match Config::load(&config_path) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(ref theme_name) = cli.theme {
        if themes.get(theme_name).is_none() {
            eprintln!("Unknown theme '{theme_name}'. Run `rattio --themes` to list themes.");
            return ExitCode::FAILURE;
        }
        config.theme = theme_name.clone();
    }
    if let Some(km) = cli.keymap {
        config.keymap = km;
    }
    if let Some(be) = cli.backend {
        config.backend = be;
    }
    if let Some(vol) = cli.volume {
        config.volume = vol;
    }
    apply_cli_visualiser_override(&mut config, cli.visualiser, cli.no_visualiser);
    if cli.animations {
        config.animations = true;
    } else if cli.no_animations {
        config.animations = false;
    }

    // Headless stream playback harness (does not modify saved preferences).
    if let Some(url) = cli.play.as_deref() {
        return run_headless_play(url, &cli.name, config.backend, config.volume, cli.seconds, cli.silent);
    }

    let stations_path = cli
        .stations
        .clone()
        .unwrap_or_else(StationLibrary::default_path);
    let mut library = match StationLibrary::load_or_seed(stations_path) {
        Ok(lib) => lib,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(json_path) = cli.import_json.as_deref() {
        return match library.import_json(json_path).and_then(|rep| {
            library.save()?;
            Ok(rep)
        }) {
            Ok(report) => {
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).unwrap_or_default()
                    );
                } else {
                    println!(
                        "Imported {} station(s) from {} ({} duplicates, {} skipped) -> {}",
                        report.added,
                        json_path.display(),
                        report.duplicates,
                        report.skipped,
                        library.path().display()
                    );
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        };
    }

    if let Some(csv_path) = cli.import_csv.as_deref() {
        return match library.import_csv(csv_path).and_then(|rep| {
            library.save()?;
            Ok(rep)
        }) {
            Ok(report) => {
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).unwrap_or_default()
                    );
                } else {
                    println!(
                        "Imported {} station(s) from {} ({} duplicates, {} skipped) -> {}",
                        report.added,
                        csv_path.display(),
                        report.duplicates,
                        report.skipped,
                        library.path().display()
                    );
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        };
    }

    if cli.list {
        return print_library(&library, cli.json);
    }

    let autoplay = if let Some(query) = cli.station.as_deref() {
        match library.match_station(query).cloned() {
            Some(st) => Some(st),
            None => {
                eprintln!("No station in your library matches '{query}'.");
                eprintln!("Run `rattio --list` to see available stations.");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    // Persist CLI overrides to config.toml when opening the TUI.
    if let Err(err) = config.save(&config_path) {
        eprintln!("warning: could not save preferences: {err}");
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(err) => {
            eprintln!("could not start async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    let player = match build_backend(config.backend, rt.handle().clone(), config.volume, cli.silent)
    {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let history = TrackHistory::load(None, config.history);
    let mut app = App::new(
        rt.handle().clone(),
        library,
        history,
        config,
        config_path,
        themes,
        player,
        autoplay,
        cli.sleep,
        !cli.no_media_keys,
    );
    match app.run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("rattio error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn build_backend(
    kind: BackendKind,
    rt: tokio::runtime::Handle,
    volume: u8,
    silent: bool,
) -> Result<Box<dyn PlayerBackend>, String> {
    match kind {
        BackendKind::Native => Ok(Box::new(NativePlayer::new(rt, volume, silent))),
        BackendKind::Mpv => MpvIpcPlayer::spawn(volume, silent)
            .map(|p| Box::new(p) as Box<dyn PlayerBackend>),
    }
}

fn print_themes(themes: &ThemeRegistry, as_json: bool) -> ExitCode {
    if as_json {
        let infos: Vec<_> = themes.entries().iter().map(|e| &e.info).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&infos).unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }

    for entry in themes.entries() {
        println!(
            "{:<14} [{:<7}]  {}",
            entry.info.name, entry.info.group, entry.info.description
        );
    }
    for warn in themes.warnings() {
        eprintln!("warning: {warn}");
    }
    ExitCode::SUCCESS
}

fn print_history(as_json: bool) -> ExitCode {
    let history = TrackHistory::load(None, true);
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(history.entries()).unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }
    if history.entries().is_empty() {
        eprintln!("No tracks logged yet. Titles appear as stations announce them.");
        return ExitCode::SUCCESS;
    }
    for entry in history.entries() {
        println!("{}  {}  ({})", entry.when_short(), entry.title, entry.station);
    }
    let _ = std::io::stdout().flush();
    let count = history.entries().len();
    eprintln!(
        "\n{count} recent {} from {}",
        if count == 1 { "track" } else { "tracks" },
        history.path().display()
    );
    ExitCode::SUCCESS
}

fn print_library(library: &StationLibrary, as_json: bool) -> ExitCode {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(library.stations()).unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }

    if library.is_empty() {
        println!("No stations in library.");
        return ExitCode::SUCCESS;
    }

    let max_name = library
        .stations()
        .iter()
        .map(|s| UnicodeWidthStr::width(s.name.as_str()))
        .max()
        .unwrap_or(10);

    for (idx, station) in library.stations().iter().enumerate() {
        let mark = if station.favorite { '*' } else { ' ' };
        let quality = station.quality_label();
        let pad = max_name.saturating_sub(UnicodeWidthStr::width(station.name.as_str()));
        println!(
            "{:02} {mark} {}{}  {:<10}  {}",
            idx + 1,
            station.name,
            " ".repeat(pad),
            quality,
            station.country
        );
    }
    let _ = std::io::stdout().flush();
    eprintln!(
        "\n{} stations in {}",
        library.len(),
        library.path().display()
    );
    ExitCode::SUCCESS
}

fn format_headless_status(status: &PlayerStatus) -> String {
    let now = &status.now_playing;
    let mut parts = vec![
        format!("[{:>9}]", status.state.as_str()),
        now.display().to_string(),
    ];
    if !now.codec.is_empty() {
        let detail = match now.bitrate {
            Some(br) => format!("({} {br}k)", now.codec),
            None => format!("({})", now.codec),
        };
        parts.push(detail);
    }
    parts.push(format!(
        "vol {}{}",
        status.volume,
        if status.muted { " MUTED" } else { "" }
    ));
    if !status.error.is_empty() {
        parts.push(format!("-- {}", status.error));
    }
    parts.join("  ")
}

fn run_headless_play(
    url: &str,
    name: &str,
    backend: BackendKind,
    volume: u8,
    seconds: f64,
    silent: bool,
) -> ExitCode {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(err) => {
            eprintln!("could not start async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    let mut player = match build_backend(backend, rt.handle().clone(), volume, silent) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    player.play(url, name);
    let deadline = if seconds > 0.0 {
        Some(Instant::now() + Duration::from_secs_f64(seconds))
    } else {
        None
    };

    let mut last_line = String::new();
    let mut code = ExitCode::SUCCESS;

    while deadline.is_none_or(|d| Instant::now() < d) {
        let status = player.status();
        let line = format_headless_status(&status);
        if line != last_line {
            println!("{line}");
            last_line = line;
        }
        if status.state == PlayerState::Error {
            code = ExitCode::FAILURE;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    player.shutdown();
    code
}
