use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::Duration;

pub trait AudioSink: Send {
    fn write_f32(&mut self, samples: &[f32]) -> Result<(), String>;
}

pub struct NullSink {
    sample_rate: u32,
    channels: u16,
}

impl NullSink {
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            sample_rate: sample_rate.max(8000),
            channels: channels.max(1),
        }
    }
}

impl AudioSink for NullSink {
    fn write_f32(&mut self, samples: &[f32]) -> Result<(), String> {
        let frames = samples.len() / self.channels as usize;
        if frames > 0 {
            let secs = frames as f64 / self.sample_rate as f64;
            std::thread::sleep(Duration::from_secs_f64(secs.min(0.1)));
        }
        Ok(())
    }
}

/// Opens the best available native audio output sink for `(sample_rate, channels)`.
pub fn open_sink(sample_rate: u32, channels: u16, silent: bool) -> Result<Box<dyn AudioSink>, String> {
    if silent {
        return Ok(Box::new(NullSink::new(sample_rate, channels)));
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(sink) = linux_pulse::PulseSimpleSink::open(sample_rate, channels) {
            return Ok(Box::new(sink));
        }
        if let Ok(sink) = CliPcmSink::open(sample_rate, channels) {
            return Ok(Box::new(sink));
        }
        Err("could not open audio output (tried libpulse-simple, pw-play, paplay, aplay)".into())
    }

    #[cfg(not(target_os = "linux"))]
    {
        non_linux_cpal::CpalSink::open(sample_rate, channels)
            .map(|s| Box::new(s) as Box<dyn AudioSink>)
    }
}

#[cfg(target_os = "linux")]
mod linux_pulse {
    use std::ffi::{CString, c_char, c_int, c_void};

    use libloading::{Library, Symbol};

    use super::AudioSink;

    const PA_STREAM_PLAYBACK: c_int = 1;
    const PA_SAMPLE_FLOAT32LE: c_int = 5;

    #[repr(C)]
    struct PaSampleSpec {
        format: c_int,
        rate: u32,
        channels: u8,
    }

    type PaSimpleNewFn = unsafe extern "C" fn(
        server: *const c_char,
        name: *const c_char,
        dir: c_int,
        dev: *const c_char,
        stream_name: *const c_char,
        ss: *const PaSampleSpec,
        map: *const c_void,
        attr: *const c_void,
        error: *mut c_int,
    ) -> *mut c_void;

    type PaSimpleWriteFn = unsafe extern "C" fn(
        s: *mut c_void,
        data: *const c_void,
        bytes: usize,
        error: *mut c_int,
    ) -> c_int;

    type PaSimpleFreeFn = unsafe extern "C" fn(s: *mut c_void);

    pub struct PulseSimpleSink {
        _lib: Library,
        handle: *mut c_void,
        write_fn: PaSimpleWriteFn,
        free_fn: PaSimpleFreeFn,
    }

    // SAFETY: `pa_simple` handle is exclusively owned and used from the single decode thread.
    unsafe impl Send for PulseSimpleSink {}

    impl PulseSimpleSink {
        pub fn open(sample_rate: u32, channels: u16) -> Result<Self, String> {
            let candidates = ["libpulse-simple.so.0", "libpulse-simple.so"];
            let mut last_err = String::new();
            let mut loaded = None;
            for name in candidates {
                match unsafe { Library::new(name) } {
                    Ok(lib) => {
                        loaded = Some(lib);
                        break;
                    }
                    Err(e) => last_err = e.to_string(),
                }
            }
            let lib = loaded.ok_or(last_err)?;

            let (new_fn, write_fn, free_fn) = unsafe {
                let n: Symbol<PaSimpleNewFn> = lib
                    .get(b"pa_simple_new\0")
                    .map_err(|e| e.to_string())?;
                let w: Symbol<PaSimpleWriteFn> = lib
                    .get(b"pa_simple_write\0")
                    .map_err(|e| e.to_string())?;
                let f: Symbol<PaSimpleFreeFn> = lib
                    .get(b"pa_simple_free\0")
                    .map_err(|e| e.to_string())?;
                (*n, *w, *f)
            };

            let app_name = CString::new("rattio").unwrap();
            let stream_name = CString::new("Internet Radio").unwrap();
            let spec = PaSampleSpec {
                format: PA_SAMPLE_FLOAT32LE,
                rate: sample_rate.max(8000),
                channels: channels.clamp(1, 8) as u8,
            };
            let mut err: c_int = 0;

            let handle = unsafe {
                new_fn(
                    std::ptr::null(),
                    app_name.as_ptr(),
                    PA_STREAM_PLAYBACK,
                    std::ptr::null(),
                    stream_name.as_ptr(),
                    &spec,
                    std::ptr::null(),
                    std::ptr::null(),
                    &mut err,
                )
            };
            if handle.is_null() {
                return Err(format!("pa_simple_new failed (code {err})"));
            }

            Ok(Self {
                _lib: lib,
                handle,
                write_fn,
                free_fn,
            })
        }
    }

    impl AudioSink for PulseSimpleSink {
        fn write_f32(&mut self, samples: &[f32]) -> Result<(), String> {
            if samples.is_empty() {
                return Ok(());
            }
            let mut err: c_int = 0;
            let bytes = std::mem::size_of_val(samples);
            let res = unsafe {
                (self.write_fn)(
                    self.handle,
                    samples.as_ptr() as *const c_void,
                    bytes,
                    &mut err,
                )
            };
            if res < 0 {
                return Err(format!("pa_simple_write failed (code {err})"));
            }
            Ok(())
        }
    }

    impl Drop for PulseSimpleSink {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    (self.free_fn)(self.handle);
                }
                self.handle = std::ptr::null_mut();
            }
        }
    }
}

/// Fallback raw PCM sink for Linux environments without `libpulse-simple.so.0`.
#[cfg(target_os = "linux")]
struct CliPcmSink {
    child: Child,
    stdin: Option<ChildStdin>,
}

#[cfg(target_os = "linux")]
impl CliPcmSink {
    fn open(sample_rate: u32, channels: u16) -> Result<Self, String> {
        let rate_str = sample_rate.max(8000).to_string();
        let ch_str = channels.clamp(1, 8).to_string();

        let attempts: [(&str, Vec<String>); 3] = [
            (
                "pw-play",
                vec![
                    "--raw".into(),
                    "--format".into(),
                    "f32".into(),
                    "--rate".into(),
                    rate_str.clone(),
                    "--channels".into(),
                    ch_str.clone(),
                    "-".into(),
                ],
            ),
            (
                "paplay",
                vec![
                    "--raw".into(),
                    "--format=float32le".into(),
                    format!("--rate={rate_str}"),
                    format!("--channels={ch_str}"),
                    "--client-name=rattio".into(),
                ],
            ),
            (
                "aplay",
                vec![
                    "-q".into(),
                    "-t".into(),
                    "raw".into(),
                    "-f".into(),
                    "FLOAT_LE".into(),
                    "-r".into(),
                    rate_str,
                    "-c".into(),
                    ch_str,
                ],
            ),
        ];

        for (bin, args) in attempts {
            if let Ok(mut child) = Command::new(bin)
                .args(&args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                let stdin = child.stdin.take();
                return Ok(Self { child, stdin });
            }
        }

        Err("no PCM playback tool found".into())
    }
}

#[cfg(target_os = "linux")]
impl AudioSink for CliPcmSink {
    fn write_f32(&mut self, samples: &[f32]) -> Result<(), String> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err("audio sink closed".into());
        };
        let bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(
                samples.as_ptr() as *const u8,
                std::mem::size_of_val(samples),
            )
        };
        stdin.write_all(bytes).map_err(|e| e.to_string())
    }
}

#[cfg(target_os = "linux")]
impl Drop for CliPcmSink {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(not(target_os = "linux"))]
mod non_linux_cpal {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    use super::AudioSink;

    pub struct CpalSink {
        _stream: cpal::Stream,
        queue: Arc<Mutex<VecDeque<f32>>>,
        src_rate: u32,
        dst_rate: u32,
        src_ch: usize,
        dst_ch: usize,
    }

    // SAFETY: `cpal::Stream` is kept alive for the decode thread lifetime.
    unsafe impl Send for CpalSink {}

    impl CpalSink {
        pub fn open(sample_rate: u32, channels: u16) -> Result<Self, String> {
            let host = cpal::default_host();
            let device = host
                .default_output_device()
                .ok_or_else(|| "no audio output device found".to_string())?;
            let config = device
                .default_output_config()
                .map_err(|e| e.to_string())?;
            let dst_rate = config.sample_rate().0;
            let dst_ch = config.channels() as usize;
            let queue: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::with_capacity(
                dst_rate as usize * dst_ch,
            )));
            let q_cb = Arc::clone(&queue);

            let stream = device
                .build_output_stream(
                    &config.into(),
                    move |data: &mut [f32], _| {
                        if let Ok(mut q) = q_cb.lock() {
                            for sample in data.iter_mut() {
                                *sample = q.pop_front().unwrap_or(0.0);
                            }
                        } else {
                            data.fill(0.0);
                        }
                    },
                    |_| {},
                    None,
                )
                .map_err(|e| e.to_string())?;
            stream.play().map_err(|e| e.to_string())?;

            Ok(Self {
                _stream: stream,
                queue,
                src_rate: sample_rate.max(8000),
                dst_rate,
                src_ch: channels.max(1) as usize,
                dst_ch,
            })
        }
    }

    impl AudioSink for CpalSink {
        fn write_f32(&mut self, samples: &[f32]) -> Result<(), String> {
            let frames = samples.len() / self.src_ch;
            if frames == 0 {
                return Ok(());
            }
            let ratio = self.dst_rate as f64 / self.src_rate as f64;
            let out_frames = ((frames as f64) * ratio).round() as usize;
            let mut converted = Vec::with_capacity(out_frames * self.dst_ch);
            for i in 0..out_frames {
                let src_f = ((i as f64) / ratio) as usize;
                let src_idx = src_f.min(frames - 1) * self.src_ch;
                for ch in 0..self.dst_ch {
                    let s = samples[src_idx + (ch % self.src_ch)];
                    converted.push(s);
                }
            }

            let max_buffered = self.dst_rate as usize * self.dst_ch / 2;
            loop {
                {
                    let mut q = self.queue.lock().map_err(|_| "audio lock poisoned".to_string())?;
                    if q.len() < max_buffered {
                        q.extend(converted);
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            Ok(())
        }
    }
}
