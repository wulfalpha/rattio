use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use tokio::io::AsyncReadExt;

use crate::audio::icy::{AdtsNormalizer, IcyDemuxer, StreamHeaders, open_radio_stream};
use crate::audio::output::open_sink;
use crate::audio::recorder::{
    RecordingEvent, RecordingStatus, StreamRecorder, extension_for_stream,
};
use crate::audio::{
    Capabilities, MeterSnapshot, NowPlaying, PlayerBackend, PlayerState, PlayerStatus, SharedMeter,
    WAVEFORM_SAMPLES, normalize_rms_linear,
};

struct SharedState {
    state: PlayerState,
    now_playing: NowPlaying,
    error: String,
    cache_seconds: f32,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            state: PlayerState::Idle,
            now_playing: NowPlaying::default(),
            error: String::new(),
            cache_seconds: 0.0,
        }
    }
}

pub struct NativePlayer {
    rt: tokio::runtime::Handle,
    shared: Arc<Mutex<SharedState>>,
    meter: Arc<SharedMeter>,
    recorder: Arc<Mutex<Option<StreamRecorder>>>,
    generation: Arc<AtomicU64>,
    volume: Arc<AtomicU8>,
    muted: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    silent: bool,
}

impl NativePlayer {
    pub fn new(rt: tokio::runtime::Handle, volume: u8, silent: bool) -> Self {
        Self {
            rt,
            shared: Arc::new(Mutex::new(SharedState::default())),
            meter: SharedMeter::new(),
            recorder: Arc::new(Mutex::new(None)),
            generation: Arc::new(AtomicU64::new(0)),
            volume: Arc::new(AtomicU8::new(volume.min(100))),
            muted: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
            silent,
        }
    }
}

impl PlayerBackend for NativePlayer {
    fn play(&mut self, url: &str, station_name: &str) {
        let session_id = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.paused.store(false, Ordering::SeqCst);
        self.meter.clear();
        if let Ok(mut rec) = self.recorder.lock() {
            if let Some(mut r) = rec.take() {
                r.stop();
            }
        }

        if let Ok(mut st) = self.shared.lock() {
            st.state = PlayerState::Buffering;
            st.error.clear();
            st.cache_seconds = 0.0;
            st.now_playing = NowPlaying {
                station: station_name.to_string(),
                ..NowPlaying::default()
            };
        }

        let url = url.to_string();
        let station_name = station_name.to_string();
        let shared = Arc::clone(&self.shared);
        let meter = Arc::clone(&self.meter);
        let recorder = Arc::clone(&self.recorder);
        let generation = Arc::clone(&self.generation);
        let volume = Arc::clone(&self.volume);
        let muted = Arc::clone(&self.muted);
        let paused = Arc::clone(&self.paused);
        let silent = self.silent;

        self.rt.spawn(async move {
            run_stream_session(
                session_id,
                url,
                station_name,
                shared,
                meter,
                recorder,
                generation,
                volume,
                muted,
                paused,
                silent,
            )
            .await;
        });
    }

    fn stop(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        self.meter.clear();
        if let Ok(mut rec) = self.recorder.lock() {
            if let Some(mut r) = rec.take() {
                r.stop();
            }
        }
        if let Ok(mut st) = self.shared.lock() {
            st.state = PlayerState::Idle;
            st.now_playing = NowPlaying::default();
            st.error.clear();
            st.cache_seconds = 0.0;
        }
    }

    fn toggle_pause(&mut self) {
        let is_active = self
            .shared
            .lock()
            .map(|st| matches!(st.state, PlayerState::Playing | PlayerState::Paused))
            .unwrap_or(false);
        if !is_active {
            return;
        }
        let next = !self.paused.load(Ordering::SeqCst);
        self.paused.store(next, Ordering::SeqCst);
        if let Ok(mut st) = self.shared.lock() {
            st.state = if next {
                PlayerState::Paused
            } else {
                PlayerState::Playing
            };
        }
    }

    fn set_volume(&mut self, volume: u8) {
        self.volume.store(volume.min(100), Ordering::SeqCst);
    }

    fn toggle_mute(&mut self) {
        let prev = self.muted.load(Ordering::SeqCst);
        self.muted.store(!prev, Ordering::SeqCst);
    }

    fn status(&self) -> PlayerStatus {
        let guard = self.shared.lock().ok();
        let (state, now_playing, error, cache_seconds) = match guard {
            Some(st) => (
                st.state,
                st.now_playing.clone(),
                st.error.clone(),
                st.cache_seconds,
            ),
            None => (PlayerState::Idle, NowPlaying::default(), String::new(), 0.0),
        };
        PlayerStatus {
            state,
            now_playing,
            volume: self.volume.load(Ordering::SeqCst),
            muted: self.muted.load(Ordering::SeqCst),
            cache_seconds,
            error,
            backend_label: "NATIVE".into(),
        }
    }

    fn meter(&self) -> MeterSnapshot {
        self.meter.snapshot()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            recording: true,
            waveform_pcm: true,
            pre_volume_rms: true,
        }
    }

    fn start_recording(&mut self) -> Result<PathBuf, String> {
        let mut guard = self
            .recorder
            .lock()
            .map_err(|_| "recorder lock poisoned".to_string())?;
        let Some(rec) = guard.as_mut() else {
            return Err("Start playing a station before recording.".into());
        };
        rec.start_stream()
    }

    fn record_current_track(&mut self) -> Result<(PathBuf, bool), String> {
        let mut guard = self
            .recorder
            .lock()
            .map_err(|_| "recorder lock poisoned".to_string())?;
        let Some(rec) = guard.as_mut() else {
            return Err("Start playing a station before recording a track.".into());
        };
        rec.start_current_track()
    }

    fn stop_recording(&mut self) -> Option<PathBuf> {
        self.recorder
            .lock()
            .ok()
            .and_then(|mut g| g.as_mut().and_then(|r| r.stop()))
    }

    fn recording_status(&self) -> RecordingStatus {
        self.recorder
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|r| r.status()))
            .unwrap_or(RecordingStatus {
                active: false,
                track_mode: false,
                elapsed_secs: 0,
                path: None,
            })
    }

    fn poll_recording_event(&mut self) -> Option<RecordingEvent> {
        self.recorder
            .lock()
            .ok()
            .and_then(|mut g| g.as_mut().and_then(|r| r.take_event()))
    }

    fn shutdown(&mut self) {
        self.stop();
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_stream_session(
    session_id: u64,
    url: String,
    station_name: String,
    shared: Arc<Mutex<SharedState>>,
    meter: Arc<SharedMeter>,
    recorder: Arc<Mutex<Option<StreamRecorder>>>,
    generation: Arc<AtomicU64>,
    volume: Arc<AtomicU8>,
    muted: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    silent: bool,
) {
    let opened = match open_radio_stream(&url).await {
        Ok(o) => o,
        Err(err) => {
            set_error_if_current(&shared, &generation, session_id, err.to_string());
            return;
        }
    };

    if generation.load(Ordering::SeqCst) != session_id {
        return;
    }

    let headers = opened.headers.clone();
    if let Ok(mut st) = shared.lock()
        && generation.load(Ordering::SeqCst) == session_id
    {
        st.now_playing.stream_name = headers.icy_name.clone();
        st.now_playing.genre = headers.icy_genre.clone();
        st.now_playing.bitrate = headers.icy_br;
        st.now_playing.codec = codec_from_content_type(&headers.content_type, &headers.final_url);
    }

    // Initialize rolling track recorder for this native stream session.
    let ext = extension_for_stream(&headers.content_type, &headers.final_url);
    let rec_name = if !station_name.is_empty() {
        station_name.clone()
    } else if !headers.icy_name.is_empty() {
        headers.icy_name.clone()
    } else {
        "stream".into()
    };
    if let Ok(mut rec_slot) = recorder.lock()
        && generation.load(Ordering::SeqCst) == session_id
    {
        *rec_slot = Some(StreamRecorder::new(rec_name, ext));
    }

    // Bounded channel between network reader and Symphonia decode thread.
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(64);
    let mut demux = IcyDemuxer::new(headers.icy_metaint);
    let is_aac = headers.content_type.to_ascii_lowercase().contains("aac")
        || headers.final_url.to_ascii_lowercase().contains(".aac");
    let mut adts_norm = if is_aac {
        Some(AdtsNormalizer::new())
    } else {
        None
    };

    // Feed any initial bytes that arrived alongside headers.
    if !opened.initial_bytes.is_empty() {
        let mut clean = Vec::with_capacity(opened.initial_bytes.len());
        let titles = demux.push(&opened.initial_bytes, &mut clean);
        apply_titles(&shared, &recorder, &generation, session_id, &titles);
        let mut out_bytes = Vec::with_capacity(clean.len());
        if let Some(norm) = adts_norm.as_mut() {
            norm.push(&clean, &mut out_bytes);
        } else {
            out_bytes = clean;
        }
        if !out_bytes.is_empty() {
            feed_recorder(&recorder, &generation, session_id, &out_bytes);
            if tx.send(out_bytes).is_err() {
                return;
            }
        }
    }

    // Spawn dedicated Symphonia decode + audio output thread.
    let dec_shared = Arc::clone(&shared);
    let dec_meter = Arc::clone(&meter);
    let dec_gen = Arc::clone(&generation);
    let dec_vol = Arc::clone(&volume);
    let dec_mute = Arc::clone(&muted);
    let dec_pause = Arc::clone(&paused);
    let dec_headers = headers.clone();
    let _station_for_dec = station_name;

    thread::Builder::new()
        .name("rattio-decode".into())
        .spawn(move || {
            let source = PipeSource::new(rx, Arc::clone(&dec_gen), session_id);
            if let Err(err) = decode_loop(
                source,
                &dec_headers,
                &dec_shared,
                &dec_meter,
                &dec_gen,
                session_id,
                &dec_vol,
                &dec_mute,
                &dec_pause,
                silent,
            ) {
                set_error_if_current(&dec_shared, &dec_gen, session_id, err);
            }
            if dec_gen.load(Ordering::SeqCst) == session_id {
                dec_meter.clear();
            }
        })
        .ok();

    let mut stream = opened.stream;
    let mut net_buf = [0u8; 8192];
    let mut clean_buf = Vec::with_capacity(8192);
    let mut norm_buf = Vec::with_capacity(8192);

    loop {
        if generation.load(Ordering::SeqCst) != session_id {
            break;
        }

        let read_res = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut net_buf)).await;
        match read_res {
            Ok(Ok(0)) => {
                set_error_if_current(&shared, &generation, session_id, "stream ended".into());
                break;
            }
            Ok(Ok(n)) => {
                clean_buf.clear();
                let titles = demux.push(&net_buf[..n], &mut clean_buf);
                apply_titles(&shared, &recorder, &generation, session_id, &titles);
                let chunk = if let Some(norm) = adts_norm.as_mut() {
                    norm_buf.clear();
                    norm.push(&clean_buf, &mut norm_buf);
                    if norm_buf.is_empty() {
                        continue;
                    }
                    norm_buf.clone()
                } else {
                    if clean_buf.is_empty() {
                        continue;
                    }
                    clean_buf.clone()
                };
                feed_recorder(&recorder, &generation, session_id, &chunk);
                // Send without blocking the tokio worker permanently if decode stopped.
                let send_ok = tokio::task::block_in_place(|| tx.send(chunk).is_ok());
                if !send_ok {
                    break;
                }
            }
            Ok(Err(err)) => {
                set_error_if_current(
                    &shared,
                    &generation,
                    session_id,
                    format!("network error: {err}"),
                );
                break;
            }
            Err(_) => {
                set_error_if_current(
                    &shared,
                    &generation,
                    session_id,
                    "stream stalled (timed out)".into(),
                );
                break;
            }
        }
    }
}

fn feed_recorder(
    recorder: &Arc<Mutex<Option<StreamRecorder>>>,
    generation: &Arc<AtomicU64>,
    session_id: u64,
    bytes: &[u8],
) {
    if generation.load(Ordering::SeqCst) != session_id {
        return;
    }
    if let Ok(mut guard) = recorder.lock()
        && let Some(rec) = guard.as_mut()
    {
        rec.on_audio_bytes(bytes);
    }
}

fn apply_titles(
    shared: &Arc<Mutex<SharedState>>,
    recorder: &Arc<Mutex<Option<StreamRecorder>>>,
    generation: &Arc<AtomicU64>,
    session_id: u64,
    titles: &[String],
) {
    if titles.is_empty() || generation.load(Ordering::SeqCst) != session_id {
        return;
    }
    if let Some(last) = titles.last()
        && let Ok(mut st) = shared.lock()
    {
        st.now_playing.title = last.clone();
    }
    if let Ok(mut guard) = recorder.lock()
        && let Some(rec) = guard.as_mut()
    {
        for title in titles {
            rec.on_title_change(title);
        }
    }
}

fn set_error_if_current(
    shared: &Arc<Mutex<SharedState>>,
    generation: &Arc<AtomicU64>,
    session_id: u64,
    msg: String,
) {
    if generation.load(Ordering::SeqCst) != session_id {
        return;
    }
    if let Ok(mut st) = shared.lock() {
        st.state = PlayerState::Error;
        st.error = msg;
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_loop(
    source: PipeSource,
    headers: &StreamHeaders,
    shared: &Arc<Mutex<SharedState>>,
    meter: &Arc<SharedMeter>,
    generation: &Arc<AtomicU64>,
    session_id: u64,
    volume: &Arc<AtomicU8>,
    muted: &Arc<AtomicBool>,
    paused: &Arc<AtomicBool>,
    silent: bool,
) -> Result<(), String> {
    let mss = MediaSourceStream::new(Box::new(source), Default::default());
    let mut hint = Hint::new();
    apply_hint(&mut hint, &headers.content_type, &headers.final_url);

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| {
            format!("unsupported stream format ({e}) — try --backend mpv if this station uses Opus/HLS")
        })?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| "no audio track found in stream".to_string())?;

    let track_id = track.id;
    let codec_params = track.codec_params.clone();
    let mut decoder = symphonia::default::get_codecs()
        .make(&codec_params, &DecoderOptions::default())
        .map_err(|e| format!("could not initialize audio decoder ({e})"))?;

    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut sink = None;
    let mut scaled: Vec<f32> = Vec::new();
    let mut wave_buf = vec![0.0f32; WAVEFORM_SAMPLES];

    loop {
        if generation.load(Ordering::SeqCst) != session_id {
            return Ok(());
        }

        if paused.load(Ordering::SeqCst) {
            meter.update(Some(0.0), None);
            thread::sleep(Duration::from_millis(30));
            continue;
        }

        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(err)) if err.kind() == io::ErrorKind::UnexpectedEof => {
                if generation.load(Ordering::SeqCst) != session_id {
                    return Ok(());
                }
                return Err("stream ended".into());
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => {
                if generation.load(Ordering::SeqCst) != session_id {
                    return Ok(());
                }
                return Err(format!("stream read error: {err}"));
            }
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(_)) => continue,
            Err(err) => return Err(format!("decode error: {err}")),
        };

        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1) as u16;
        let sample_rate = spec.rate;

        if sink.is_none() {
            let opened_sink = open_sink(sample_rate, channels, silent)?;
            sink = Some(opened_sink);

            if let Ok(mut st) = shared.lock()
                && generation.load(Ordering::SeqCst) == session_id
            {
                if st.now_playing.codec.is_empty() {
                    st.now_playing.codec = format!("{:?}", codec_params.codec);
                }
                if !paused.load(Ordering::SeqCst) {
                    st.state = PlayerState::Playing;
                }
                st.cache_seconds = 1.0;
            }
        }

        let buf = sample_buf.get_or_insert_with(|| {
            SampleBuffer::<f32>::new(decoded.capacity() as u64, spec)
        });
        buf.copy_interleaved_ref(decoded);
        let raw_samples = buf.samples();
        if raw_samples.is_empty() {
            continue;
        }

        // Pre-volume RMS & waveform tap (keeps dancing while muted!).
        let mut sum_sq = 0.0f64;
        for &s in raw_samples {
            let v = s as f64;
            sum_sq += v * v;
        }
        let rms_linear = (sum_sq / raw_samples.len() as f64).sqrt() as f32;
        let rms_norm = normalize_rms_linear(rms_linear);

        let frames = raw_samples.len() / channels as usize;
        if frames > 0 {
            for (i, slot) in wave_buf.iter_mut().enumerate() {
                let frame_idx = (i * frames) / WAVEFORM_SAMPLES;
                let base = frame_idx * channels as usize;
                let mono = if channels >= 2 {
                    0.5 * (raw_samples[base] + raw_samples[base + 1])
                } else {
                    raw_samples[base]
                };
                *slot = mono.clamp(-1.0, 1.0);
            }
        }
        meter.update(Some(rms_norm), Some(&wave_buf));

        // Apply volume/mute gain before pushing to audio hardware.
        let gain = if muted.load(Ordering::SeqCst) {
            0.0
        } else {
            let v = volume.load(Ordering::SeqCst) as f32 / 100.0;
            v * v // perceptual-ish taper
        };
        scaled.clear();
        scaled.extend(raw_samples.iter().map(|&s| (s * gain).clamp(-1.0, 1.0)));

        if let Some(audio_sink) = sink.as_mut() {
            audio_sink.write_f32(&scaled)?;
        }
    }
}

fn apply_hint(hint: &mut Hint, content_type: &str, url: &str) {
    let ct = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !ct.is_empty() {
        hint.mime_type(&ct);
    }
    if ct.contains("mpeg") || ct.contains("mp3") {
        hint.with_extension("mp3");
    } else if ct.contains("aac") {
        hint.with_extension("aac");
    } else if ct.contains("ogg") {
        hint.with_extension("ogg");
    } else if ct.contains("flac") {
        hint.with_extension("flac");
    } else if let Some(ext) = url
        .split('?')
        .next()
        .and_then(|p| p.rsplit('.').next())
        .filter(|e| matches!(e.to_ascii_lowercase().as_str(), "mp3" | "aac" | "ogg" | "flac"))
    {
        hint.with_extension(&ext.to_ascii_lowercase());
    }
}

fn codec_from_content_type(content_type: &str, url: &str) -> String {
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("mpeg") || ct.contains("mp3") {
        "MP3".into()
    } else if ct.contains("aac") {
        "AAC".into()
    } else if ct.contains("ogg") {
        "OGG".into()
    } else if ct.contains("flac") {
        "FLAC".into()
    } else if url.to_ascii_lowercase().contains(".aac") {
        "AAC".into()
    } else if url.to_ascii_lowercase().contains(".ogg") {
        "OGG".into()
    } else if url.to_ascii_lowercase().contains(".mp3") {
        "MP3".into()
    } else {
        String::new()
    }
}

struct PipeSource {
    rx: Mutex<mpsc::Receiver<Vec<u8>>>,
    cur: Vec<u8>,
    pos: usize,
    generation: Arc<AtomicU64>,
    my_gen: u64,
}

impl PipeSource {
    fn new(rx: mpsc::Receiver<Vec<u8>>, generation: Arc<AtomicU64>, my_gen: u64) -> Self {
        Self {
            rx: Mutex::new(rx),
            cur: Vec::new(),
            pos: 0,
            generation,
            my_gen,
        }
    }
}

impl Read for PipeSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.generation.load(Ordering::SeqCst) != self.my_gen {
                return Ok(0);
            }
            if self.pos < self.cur.len() {
                let avail = &self.cur[self.pos..];
                let n = avail.len().min(buf.len());
                buf[..n].copy_from_slice(&avail[..n]);
                self.pos += n;
                return Ok(n);
            }
            let recv_res = self
                .rx
                .lock()
                .map_err(|_| io::Error::other("pipe lock poisoned"))?
                .recv_timeout(Duration::from_millis(100));
            match recv_res {
                Ok(chunk) => {
                    self.cur = chunk;
                    self.pos = 0;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(0),
            }
        }
    }
}

impl Seek for PipeSource {
    fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "live radio streams are not seekable",
        ))
    }
}

impl MediaSource for PipeSource {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}
