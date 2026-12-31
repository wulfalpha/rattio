use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use rustls::pki_types::ServerName;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

pub const USER_AGENT: &str = concat!("rattio/", env!("CARGO_PKG_VERSION"));
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_REDIRECTS: usize = 6;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_PLAYLIST_BYTES: usize = 64 * 1024;

#[derive(Debug, Error)]
pub enum StreamError {
    #[error("invalid stream URL '{0}'")]
    InvalidUrl(String),
    #[error("too many redirects while opening stream")]
    TooManyRedirects,
    #[error("HLS (.m3u8) streams require the mpv backend — run with --backend mpv or set backend = \"mpv\" in config.toml")]
    HlsUnsupported,
    #[error("connection timed out")]
    Timeout,
    #[error("HTTP error {0}")]
    HttpStatus(u16),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS error: {0}")]
    Tls(String),
    #[error("playlist contained no playable stream URL")]
    EmptyPlaylist,
}

#[derive(Debug, Clone)]
pub struct StreamHeaders {
    pub final_url: String,
    pub content_type: String,
    pub icy_metaint: Option<usize>,
    pub icy_name: String,
    pub icy_genre: String,
    pub icy_br: Option<u32>,
}

pub enum TransportStream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

impl AsyncRead for TransportStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for TransportStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

pub struct OpenedStream {
    pub headers: StreamHeaders,
    pub stream: TransportStream,
    pub initial_bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

impl ParsedUrl {
    fn parse(raw: &str) -> Result<Self, StreamError> {
        let trimmed = raw.trim();
        let (https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = trimmed.strip_prefix("http://") {
            (false, r)
        } else {
            return Err(StreamError::InvalidUrl(raw.into()));
        };

        let (authority, path_and_query) = match rest.find('/') {
            Some(idx) => (&rest[..idx], rest[idx..].to_string()),
            None => (rest, "/".to_string()),
        };
        if authority.is_empty() {
            return Err(StreamError::InvalidUrl(raw.into()));
        }

        // Strip optional userinfo
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        let default_port = if https { 443 } else { 80 };

        let (host, port) = if let Some(bracketed) = host_port.strip_prefix('[') {
            let end = bracketed
                .find(']')
                .ok_or_else(|| StreamError::InvalidUrl(raw.into()))?;
            let host = bracketed[..end].to_string();
            let port_part = &bracketed[end + 1..];
            let port = if let Some(p) = port_part.strip_prefix(':') {
                p.parse::<u16>()
                    .map_err(|_| StreamError::InvalidUrl(raw.into()))?
            } else {
                default_port
            };
            (host, port)
        } else if let Some((h, p)) = host_port.rsplit_once(':') {
            let port = p
                .parse::<u16>()
                .map_err(|_| StreamError::InvalidUrl(raw.into()))?;
            (h.to_string(), port)
        } else {
            (host_port.to_string(), default_port)
        };

        if host.is_empty() {
            return Err(StreamError::InvalidUrl(raw.into()));
        }

        Ok(Self {
            https,
            host,
            port,
            path_and_query,
        })
    }

    fn resolve_location(&self, location: &str) -> String {
        let loc = location.trim();
        if loc.starts_with("http://") || loc.starts_with("https://") {
            return loc.to_string();
        }
        let scheme = if self.https { "https" } else { "http" };
        let default_port = if self.https { 443 } else { 80 };
        let host_header = if self.port == default_port {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        };
        if loc.starts_with("//") {
            format!("{scheme}:{loc}")
        } else if loc.starts_with('/') {
            format!("{scheme}://{host_header}{loc}")
        } else {
            format!("{scheme}://{host_header}/{loc}")
        }
    }
}

/// Opens an internet radio stream over HTTP/HTTPS, resolving redirects, `.m3u`/`.pls`
/// playlists, and legacy SHOUTcast v1 (`ICY 200 OK`) status lines natively.
pub async fn open_radio_stream(initial_url: &str) -> Result<OpenedStream, StreamError> {
    let mut url = initial_url.trim().to_string();
    let mut playlist_hops = 0usize;

    loop {
        if is_hls_url(&url) {
            return Err(StreamError::HlsUnsupported);
        }

        let mut opened = open_with_redirects(&url).await?;
        let ct = opened.headers.content_type.to_ascii_lowercase();

        if ct.contains("mpegurl") && url.to_ascii_lowercase().contains(".m3u8") {
            return Err(StreamError::HlsUnsupported);
        }

        let looks_like_playlist = ct.contains("audio/x-scpls")
            || ct.contains("application/pls")
            || ct.contains("audio/x-mpegurl")
            || ct.contains("audio/mpegurl")
            || ct.contains("application/vnd.apple.mpegurl")
            || url.to_ascii_lowercase().ends_with(".pls")
            || url.to_ascii_lowercase().ends_with(".m3u");

        if looks_like_playlist && playlist_hops < 2 {
            playlist_hops += 1;
            let mut body = std::mem::take(&mut opened.initial_bytes);
            let mut buf = [0u8; 4096];
            while body.len() < MAX_PLAYLIST_BYTES {
                match timeout(Duration::from_secs(5), opened.stream.read(&mut buf)).await {
                    Ok(Ok(0)) => break,
                    Ok(Ok(n)) => body.extend_from_slice(&buf[..n]),
                    Ok(Err(_)) | Err(_) => break,
                }
            }
            let text = String::from_utf8_lossy(&body);
            if text.contains("#EXT-X-TARGETDURATION") || text.contains("#EXT-X-STREAM-INF") {
                return Err(StreamError::HlsUnsupported);
            }
            if let Some(next_url) = parse_playlist_url(&text) {
                url = next_url;
                continue;
            }
            return Err(StreamError::EmptyPlaylist);
        }

        return Ok(opened);
    }
}

async fn open_with_redirects(start_url: &str) -> Result<OpenedStream, StreamError> {
    let mut current_url = start_url.to_string();

    for _ in 0..=MAX_REDIRECTS {
        let parsed = ParsedUrl::parse(&current_url)?;
        let addr = format!("{}:{}", parsed.host, parsed.port);
        let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr))
            .await
            .map_err(|_| StreamError::Timeout)??;
        let _ = tcp.set_nodelay(true);

        let mut transport = if parsed.https {
            let connector = build_tls_connector();
            let server_name = ServerName::try_from(parsed.host.clone())
                .map_err(|_| StreamError::InvalidUrl(current_url.clone()))?;
            let tls = timeout(CONNECT_TIMEOUT, connector.connect(server_name, tcp))
                .await
                .map_err(|_| StreamError::Timeout)?
                .map_err(|e| StreamError::Tls(e.to_string()))?;
            TransportStream::Tls(Box::new(tls))
        } else {
            TransportStream::Plain(tcp)
        };

        let default_port = if parsed.https { 443 } else { 80 };
        let host_hdr = if parsed.port == default_port {
            parsed.host.clone()
        } else {
            format!("{}:{}", parsed.host, parsed.port)
        };

        let request = format!(
            "GET {} HTTP/1.1\r\n\
             Host: {}\r\n\
             User-Agent: {}\r\n\
             Accept: */*\r\n\
             Icy-MetaData: 1\r\n\
             Connection: close\r\n\r\n",
            parsed.path_and_query, host_hdr, USER_AGENT
        );

        timeout(CONNECT_TIMEOUT, transport.write_all(request.as_bytes()))
            .await
            .map_err(|_| StreamError::Timeout)??;

        let (status_code, headers_map, initial_bytes) = read_response_headers(&mut transport).await?;

        if matches!(status_code, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = headers_map.get("location") {
                current_url = parsed.resolve_location(loc);
                continue;
            }
            return Err(StreamError::HttpStatus(status_code));
        }

        if status_code >= 400 {
            return Err(StreamError::HttpStatus(status_code));
        }

        let icy_metaint = headers_map
            .get("icy-metaint")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0);
        let icy_br = headers_map
            .get("icy-br")
            .and_then(|v| v.split(',').next())
            .and_then(|v| v.trim().parse::<u32>().ok())
            .filter(|&n| n > 0);

        let headers = StreamHeaders {
            final_url: current_url,
            content_type: headers_map
                .get("content-type")
                .cloned()
                .unwrap_or_default(),
            icy_metaint,
            icy_name: headers_map
                .get("icy-name")
                .map(|s| repair_mojibake(s.trim()))
                .unwrap_or_default(),
            icy_genre: headers_map
                .get("icy-genre")
                .map(|s| repair_mojibake(s.trim()))
                .unwrap_or_default(),
            icy_br,
        };

        return Ok(OpenedStream {
            headers,
            stream: transport,
            initial_bytes,
        });
    }

    Err(StreamError::TooManyRedirects)
}

#[allow(deprecated)]
fn build_tls_connector() -> TlsConnector {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("default TLS protocol versions must be valid")
        .with_root_certificates(root_store)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

async fn read_response_headers(
    stream: &mut TransportStream,
) -> Result<(u16, HashMap<String, String>, Vec<u8>), StreamError> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 1024];

    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(StreamError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP header block too large",
            )));
        }
        let n = timeout(CONNECT_TIMEOUT, stream.read(&mut tmp))
            .await
            .map_err(|_| StreamError::Timeout)??;
        if n == 0 {
            return Err(StreamError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "stream closed before headers finished",
            )));
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let (head_bytes, rest) = buf.split_at(header_end.0);
    let body_prefix = rest[header_end.1..].to_vec();
    let head_str = String::from_utf8_lossy(head_bytes);
    let mut lines = head_str.lines();

    let status_line = lines.next().unwrap_or("").trim();
    let status_code = parse_status_line(status_line).ok_or_else(|| {
        StreamError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("unrecognized status line: {status_line}"),
        ))
    })?;

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    Ok((status_code, headers, body_prefix))
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some((pos, 4));
    }
    if let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
        return Some((pos, 2));
    }
    None
}

/// Parses both standard `HTTP/1.1 200 OK` and legacy SHOUTcast v1 `ICY 200 OK`.
pub fn parse_status_line(line: &str) -> Option<u16> {
    let mut parts = line.split_whitespace();
    let proto = parts.next()?;
    if !proto.starts_with("HTTP/") && !proto.eq_ignore_ascii_case("ICY") {
        return None;
    }
    parts.next()?.parse::<u16>().ok()
}

pub fn is_hls_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let path = lower.split('?').next().unwrap_or(&lower);
    path.ends_with(".m3u8")
}

/// Extracts the first `http://` or `https://` stream URL from an `.m3u` or `.pls` playlist.
pub fn parse_playlist_url(body: &str) -> Option<String> {
    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((_, val)) = line.split_once('=') {
            let trimmed = val.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                return Some(trimmed.to_string());
            }
        }
        if line.starts_with("http://") || line.starts_with("https://") {
            return Some(line.to_string());
        }
    }
    None
}

/// Strips inline `Icy-MetaInt` metadata blocks from an audio stream and yields
/// clean audio bytes plus any newly announced `StreamTitle`.
#[derive(Debug)]
pub struct IcyDemuxer {
    metaint: Option<usize>,
    state: DemuxState,
    meta_buf: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
enum DemuxState {
    Audio { remaining: usize },
    MetaLength,
    MetaPayload { remaining: usize },
}

impl IcyDemuxer {
    pub fn new(metaint: Option<usize>) -> Self {
        let state = match metaint {
            Some(n) if n > 0 => DemuxState::Audio { remaining: n },
            _ => DemuxState::Audio {
                remaining: usize::MAX,
            },
        };
        Self {
            metaint: metaint.filter(|&n| n > 0),
            state,
            meta_buf: Vec::new(),
        }
    }

    pub fn push(&mut self, input: &[u8], audio_out: &mut Vec<u8>) -> Vec<String> {
        let mut titles = Vec::new();
        if self.metaint.is_none() {
            audio_out.extend_from_slice(input);
            return titles;
        }
        let interval = self.metaint.unwrap();
        let mut pos = 0usize;

        while pos < input.len() {
            match self.state {
                DemuxState::Audio { remaining } => {
                    let take = remaining.min(input.len() - pos);
                    audio_out.extend_from_slice(&input[pos..pos + take]);
                    pos += take;
                    if remaining - take == 0 {
                        self.state = DemuxState::MetaLength;
                    } else {
                        self.state = DemuxState::Audio {
                            remaining: remaining - take,
                        };
                    }
                }
                DemuxState::MetaLength => {
                    let len = (input[pos] as usize) * 16;
                    pos += 1;
                    self.meta_buf.clear();
                    if len == 0 {
                        self.state = DemuxState::Audio {
                            remaining: interval,
                        };
                    } else {
                        self.state = DemuxState::MetaPayload { remaining: len };
                    }
                }
                DemuxState::MetaPayload { remaining } => {
                    let take = remaining.min(input.len() - pos);
                    self.meta_buf.extend_from_slice(&input[pos..pos + take]);
                    pos += take;
                    if remaining - take == 0 {
                        if let Some(title) = parse_icy_stream_title(&self.meta_buf) {
                            titles.push(title);
                        }
                        self.meta_buf.clear();
                        self.state = DemuxState::Audio {
                            remaining: interval,
                        };
                    } else {
                        self.state = DemuxState::MetaPayload {
                            remaining: remaining - take,
                        };
                    }
                }
            }
        }
        titles
    }
}

pub fn parse_icy_stream_title(raw: &[u8]) -> Option<String> {
    let trimmed = raw
        .iter()
        .copied()
        .take_while(|&b| b != 0)
        .collect::<Vec<u8>>();
    if trimmed.is_empty() {
        return None;
    }
    let text = match std::str::from_utf8(&trimmed) {
        Ok(s) => s.to_string(),
        Err(_) => trimmed.iter().map(|&b| b as char).collect(),
    };

    let marker = "StreamTitle='";
    let start = text.find(marker)? + marker.len();
    let rest = &text[start..];
    let end = rest
        .find("';")
        .or_else(|| rest.rfind('\''))
        .unwrap_or(rest.len());
    let title = repair_mojibake(rest[..end].trim());
    if title.is_empty() { None } else { Some(title) }
}

/// Repairs stations that double-encode UTF-8 through Latin-1 (e.g. `BachliÃ±ski` -> `Bachliñski`).
pub fn repair_mojibake(input: &str) -> String {
    if input.is_ascii() {
        return input.to_string();
    }
    // Check if every char fits in u8 (Latin-1 range); if reinterpreting those
    // bytes as UTF-8 succeeds and produces non-ASCII characters, return it.
    let mut latin1 = Vec::with_capacity(input.len());
    for ch in input.chars() {
        if (ch as u32) <= 0xFF {
            latin1.push(ch as u8);
        } else {
            return input.to_string();
        }
    }
    match String::from_utf8(latin1) {
        Ok(repaired) if repaired != input => repaired,
        _ => input.to_string(),
    }
}

/// Synchronizes live AAC ADTS radio streams onto true frame boundaries and
/// normalizes MPEG-2 (`0xFFF9`) / CRC-protected (`0xFFF0`/`0xFFF8`) ADTS headers
/// into MPEG-4 no-CRC (`0xFFF1`) packets that Symphonia 0.5's `AdtsReader` expects.
#[derive(Debug, Default)]
pub struct AdtsNormalizer {
    buf: Vec<u8>,
    synced: bool,
}

#[derive(Debug, Clone, Copy)]
struct ParsedAdts {
    header_len: usize,
    frame_len: usize,
    sr_idx: u8,
    chan_cfg: u8,
}

impl AdtsNormalizer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) {
        self.buf.extend_from_slice(input);

        loop {
            if !self.synced {
                match find_verified_adts_offset(&self.buf) {
                    Some(offset) => {
                        if offset > 0 {
                            self.buf.drain(..offset);
                        }
                        self.synced = true;
                    }
                    None => {
                        // Keep a tail window in case a frame spans chunks, but prevent unbounded growth.
                        if self.buf.len() > 16 * 1024 {
                            let drop_n = self.buf.len() - 8 * 1024;
                            self.buf.drain(..drop_n);
                        }
                        break;
                    }
                }
            }

            if self.buf.len() < 7 {
                break;
            }

            let Some(hdr) = parse_adts_header(&self.buf) else {
                // Lost sync; drop one byte and re-lock on next verified pair.
                self.buf.drain(..1);
                self.synced = false;
                continue;
            };

            if self.buf.len() < hdr.frame_len {
                break;
            }

            let frame = &self.buf[..hdr.frame_len];
            emit_normalized_adts_frame(frame, hdr, out);
            self.buf.drain(..hdr.frame_len);
        }
    }
}

fn parse_adts_header(buf: &[u8]) -> Option<ParsedAdts> {
    if buf.len() < 7 {
        return None;
    }
    if buf[0] != 0xFF || (buf[1] & 0xF6) != 0xF0 {
        return None;
    }
    let protection_absent = (buf[1] & 0x01) != 0;
    let header_len = if protection_absent { 7 } else { 9 };
    let sr_idx = (buf[2] >> 2) & 0x0F;
    if sr_idx >= 13 {
        return None;
    }
    let chan_cfg = ((buf[2] & 0x01) << 2) | ((buf[3] >> 6) & 0x03);
    let frame_len =
        (((buf[3] & 0x03) as usize) << 11) | ((buf[4] as usize) << 3) | (((buf[5] >> 5) & 0x07) as usize);
    let num_blocks = buf[6] & 0x03;
    if frame_len < header_len || frame_len > 8192 || num_blocks != 0 {
        return None;
    }
    Some(ParsedAdts {
        header_len,
        frame_len,
        sr_idx,
        chan_cfg,
    })
}

fn find_verified_adts_offset(buf: &[u8]) -> Option<usize> {
    if buf.len() < 14 {
        return None;
    }
    for i in 0..=buf.len().saturating_sub(14) {
        let Some(h1) = parse_adts_header(&buf[i..]) else {
            continue;
        };
        let next = i + h1.frame_len;
        if next + 7 > buf.len() {
            // Wait for more bytes before deciding on this candidate.
            return None;
        }
        if let Some(h2) = parse_adts_header(&buf[next..])
            && h2.sr_idx == h1.sr_idx
            && h2.chan_cfg == h1.chan_cfg
        {
            return Some(i);
        }
    }
    None
}

fn emit_normalized_adts_frame(frame: &[u8], hdr: ParsedAdts, out: &mut Vec<u8>) {
    if hdr.header_len == 7 {
        out.push(0xFF);
        out.push(0xF1); // MPEG-4 ADTS, no CRC
        out.extend_from_slice(&frame[2..]);
    } else {
        // Strip the 2-byte CRC and update the 13-bit ADTS frame length.
        let new_len = hdr.frame_len - 2;
        out.push(0xFF);
        out.push(0xF1);
        out.push(frame[2]);
        out.push((frame[3] & 0xFC) | (((new_len >> 11) & 0x03) as u8));
        out.push(((new_len >> 3) & 0xFF) as u8);
        out.push((((new_len & 0x07) as u8) << 5) | (frame[5] & 0x1F));
        out.push(frame[6]);
        out.extend_from_slice(&frame[9..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shoutcast_v1_and_http_status_lines() {
        assert_eq!(parse_status_line("ICY 200 OK"), Some(200));
        assert_eq!(parse_status_line("HTTP/1.1 200 OK"), Some(200));
        assert_eq!(parse_status_line("HTTP/1.0 302 Found"), Some(302));
        assert_eq!(parse_status_line("GARBAGE"), None);
    }

    #[test]
    fn icy_demuxer_strips_metadata_and_extracts_title() {
        let mut demux = IcyDemuxer::new(Some(4));
        let mut meta_block = b"StreamTitle='Artist - Song';".to_vec();
        while !meta_block.len().is_multiple_of(16) {
            meta_block.push(0);
        }
        let len_byte = (meta_block.len() / 16) as u8;

        let mut wire = Vec::new();
        wire.extend_from_slice(b"ABCD");
        wire.push(len_byte);
        wire.extend_from_slice(&meta_block);
        wire.extend_from_slice(b"EFGH");
        wire.push(0); // empty metadata block
        wire.extend_from_slice(b"IJ");

        let mut audio = Vec::new();
        let titles = demux.push(&wire, &mut audio);
        assert_eq!(audio, b"ABCDEFGHIJ");
        assert_eq!(titles, vec!["Artist - Song"]);
    }

    #[test]
    fn repairs_double_encoded_utf8_mojibake() {
        assert_eq!(repair_mojibake("BachliÃ±ski"), "Bachliñski");
        assert_eq!(repair_mojibake("Plain ASCII"), "Plain ASCII");
        assert_eq!(repair_mojibake("Café déjà vu"), "Café déjà vu");
    }

    #[test]
    fn parses_pls_and_m3u_playlists() {
        let pls = "[playlist]\nNumberOfEntries=1\nFile1=https://ice2.somafm.com/groovesalad-128-mp3\n";
        assert_eq!(
            parse_playlist_url(pls).as_deref(),
            Some("https://ice2.somafm.com/groovesalad-128-mp3")
        );
        let m3u = "#EXTM3U\n#EXTINF:-1,Test\nhttp://stream.example.com/live.mp3\n";
        assert_eq!(
            parse_playlist_url(m3u).as_deref(),
            Some("http://stream.example.com/live.mp3")
        );
    }

    #[test]
    fn adts_normalizer_syncs_mid_stream_and_converts_mpeg2_to_mpeg4() {
        // Build two valid 10-byte MPEG-2 ADTS frames (0xFF 0xF9, 44.1kHz sr_idx=4, stereo=2)
        // preceded by mid-frame junk containing a false 0xFF 0xF1 syncword.
        let make_frame = |id_byte: u8, payload: [u8; 3]| -> Vec<u8> {
            let len: usize = 10;
            vec![
                0xFF,
                id_byte,
                (1 << 6) | (4 << 2), // AAC-LC, 44.1kHz
                (2 << 6) | (((len >> 11) & 0x03) as u8),
                ((len >> 3) & 0xFF) as u8,
                (((len & 0x07) as u8) << 5) | 0x1F,
                0xFC, // num_blocks = 0
                payload[0],
                payload[1],
                payload[2],
            ]
        };

        let mut wire = vec![0xAA, 0xFF, 0xF1, 0x99, 0x99, 0x99, 0xFF]; // false sync junk
        wire.extend_from_slice(&make_frame(0xF9, [1, 2, 3]));
        wire.extend_from_slice(&make_frame(0xF9, [4, 5, 6]));

        let mut norm = AdtsNormalizer::new();
        let mut out = Vec::new();
        norm.push(&wire, &mut out);
        assert_eq!(out.len(), 20);
        assert_eq!(&out[0..2], &[0xFF, 0xF1]);
        assert_eq!(&out[7..10], &[1, 2, 3]);
        assert_eq!(&out[10..12], &[0xFF, 0xF1]);
        assert_eq!(&out[17..20], &[4, 5, 6]);
    }
}
