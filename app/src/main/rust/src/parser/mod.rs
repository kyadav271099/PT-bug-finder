pub mod fallback_formats;
pub mod perfetto_decoder;
pub mod proto_wire;

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Instant;

use flate2::read::{DeflateDecoder, MultiGzDecoder, ZlibDecoder};
use memmap2::MmapOptions;

use crate::db::{IngestSink, TraceDatabase};
use crate::models::{
    read_self_rss_bytes, EngineError, EngineResult, ParseProgress, RuntimeMemoryBudget,
    TraceFormat, TraceSummary,
};
use crate::parser::fallback_formats::{parse_chrome_trace_json, parse_systrace_or_ftrace};
use crate::parser::perfetto_decoder::PerfettoDecoder;
use crate::parser::proto_wire::{find_next_packet_tag, peek_trace_packet_frame};

const MMAP_EVICT_CHUNK_BYTES: usize = 16 * 1024 * 1024;

/// Safe streaming packet carry ceiling (64 MiB), independent of low-RAM `mmap_window_bytes`,
/// so large `CompressedPackets` (field 50) and `HeapGraph` packets never fail mid-stream.
const MAX_STREAM_CARRY_BYTES: usize = 64 * 1024 * 1024;
const PEEK_HEADER_BYTES: usize = 512;
const MAX_DECOMPRESS_DEPTH: u8 = 4;

/// Rich ingestion telemetry returned to JNI for structured `PTBugFinderRust` logging.
pub struct IngestOutcome {
    pub summary: TraceSummary,
    pub format_label: String,
    pub ingestion_mode: String,
    pub st_size_bytes: u64,
    pub bytes_read: u64,
    pub packets_decoded: u64,
    pub compressed_packets_inflated: u64,
    pub elapsed_ms: u64,
}

/// Detect trace format strictly from magic/header bytes (never trusting file extension alone).
pub fn detect_format(head: &[u8]) -> TraceFormat {
    if head.len() >= 2 && head[0] == 0x1F && head[1] == 0x8B {
        return TraceFormat::PerfettoGzip;
    }
    if is_zlib_header(head) {
        return TraceFormat::PerfettoZlib;
    }
    if head.len() >= 4
        && head[0] == b'P'
        && head[1] == b'K'
        && ((head[2] == 0x03 && head[3] == 0x04)
            || (head[2] == 0x05 && head[3] == 0x06)
            || (head[2] == 0x07 && head[3] == 0x08))
    {
        return TraceFormat::PerfettoZip;
    }
    let trimmed = head
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map(|i| &head[i..])
        .unwrap_or(&[]);
    if trimmed.is_empty() {
        return TraceFormat::Unknown;
    }
    if trimmed[0] == b'{' || trimmed[0] == b'[' {
        return TraceFormat::ChromeTraceJson;
    }
    let preview = std::str::from_utf8(&trimmed[..trimmed.len().min(512)]).unwrap_or("");
    let lower = preview.to_ascii_lowercase();
    if lower.starts_with("<!doctype html")
        || lower.starts_with("<html")
        || lower.contains("trace-data")
    {
        return TraceFormat::SystraceHtml;
    }
    if preview.starts_with("# tracer:")
        || preview.contains("tracing_mark_write:")
        || preview.contains("sched_switch:")
    {
        return TraceFormat::RawFtraceText;
    }
    // Top-level Perfetto `Trace { repeated TracePacket packet = 1; }` begins with field 1, wire 2 (`0x0A`).
    if head[0] == 0x0A {
        return TraceFormat::PerfettoProtobuf;
    }
    // Also detect leading null/padding or alternative valid Perfetto varint tag framing inside first bytes.
    if looks_like_perfetto_stream(head) {
        return TraceFormat::PerfettoProtobuf;
    }
    TraceFormat::Unknown
}

#[inline]
fn is_zlib_header(head: &[u8]) -> bool {
    if head.len() < 2 || head[0] != 0x78 {
        return false;
    }
    matches!(head[1], 0x01 | 0x5E | 0x9C | 0xDA)
        && (((head[0] as u16) << 8 | head[1] as u16) % 31 == 0)
}

fn looks_like_perfetto_stream(head: &[u8]) -> bool {
    let limit = head.len().min(32);
    for i in 0..limit {
        if head[i] == 0x0A {
            if let Ok(Some((start, end))) = peek_trace_packet_frame(&head[i..]) {
                if end > start {
                    return true;
                }
            }
        }
        // Only skip zero padding bytes before the first packet tag.
        if head[i] != 0x00 {
            break;
        }
    }
    false
}

/// Ingest a trace from a detached POSIX FD (transferred from Android SAF `ParcelFileDescriptor`).
pub fn ingest_from_fd(
    fd: i32,
    db: &mut TraceDatabase,
    budget: RuntimeMemoryBudget,
    progress: &ParseProgress,
) -> EngineResult<TraceSummary> {
    ingest_from_fd_named(fd, "trace.perfetto-trace", db, budget, progress).map(|o| o.summary)
}

/// Ingest a trace from a detached POSIX FD with structured logging telemetry.
pub fn ingest_from_fd_named(
    fd: i32,
    display_name: &str,
    db: &mut TraceDatabase,
    budget: RuntimeMemoryBudget,
    progress: &ParseProgress,
) -> EngineResult<IngestOutcome> {
    if fd < 0 {
        return Err(EngineError::InvalidFd(fd));
    }
    // SAFETY: Caller explicitly detached ownership from Android `ParcelFileDescriptor`.
    // Immediately wrapping in `OwnedFd` guarantees zero FD leaks across every error path.
    let owned_fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let file = File::from(owned_fd);
    ingest_file(file, display_name, db, budget, progress)
}

/// Ingest a trace from a local filesystem path.
pub fn ingest_from_path(
    path: &Path,
    db: &mut TraceDatabase,
    budget: RuntimeMemoryBudget,
    progress: &ParseProgress,
) -> EngineResult<TraceSummary> {
    let label = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "trace.perfetto-trace".into());
    ingest_from_path_named(path, &label, db, budget, progress).map(|o| o.summary)
}

/// Ingest a trace from a local filesystem path with structured logging telemetry.
pub fn ingest_from_path_named(
    path: &Path,
    display_name: &str,
    db: &mut TraceDatabase,
    budget: RuntimeMemoryBudget,
    progress: &ParseProgress,
) -> EngineResult<IngestOutcome> {
    let file = File::open(path)?;
    ingest_file(file, display_name, db, budget, progress)
}

struct FileProbe {
    is_regular: bool,
    st_size: u64,
    seekable: bool,
}

fn probe_fd(file: &File) -> FileProbe {
    let raw_fd = file.as_raw_fd();
    // SAFETY: `lseek(fd, 0, SEEK_SET)` on a valid owned FD is safe; ignore `ESPIPE` for pipes/SAF streams.
    let seek_rc = unsafe { libc::lseek(raw_fd, 0, libc::SEEK_SET) };
    let seekable = if seek_rc >= 0 {
        true
    } else {
        let errno = std::io::Error::last_os_error().raw_os_error();
        if errno != Some(libc::ESPIPE) {
            log::warn!("lseek(0) returned errno={errno:?}; continuing in stream mode");
        }
        false
    };

    // SAFETY: zeroed `libc::stat` filled by `fstat` on a valid owned FD.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let fstat_rc = unsafe { libc::fstat(raw_fd, &mut st) };
    if fstat_rc != 0 {
        let errno = std::io::Error::last_os_error().raw_os_error();
        log::warn!("fstat() failed errno={errno:?}; assuming non-regular stream");
        return FileProbe {
            is_regular: false,
            st_size: 0,
            seekable,
        };
    }

    let is_regular = (st.st_mode & libc::S_IFMT) == libc::S_IFREG;
    let st_size = if is_regular && st.st_size > 0 {
        st.st_size as u64
    } else {
        0
    };
    FileProbe {
        is_regular,
        st_size,
        seekable,
    }
}

fn read_peek(reader: &mut dyn Read, max_bytes: usize) -> EngineResult<Vec<u8>> {
    let mut buf = vec![0u8; max_bytes];
    let mut filled = 0usize;
    while filled < max_bytes {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(EngineError::Io(e)),
        }
    }
    buf.truncate(filled);
    Ok(buf)
}

fn ingest_file(
    mut file: File,
    display_name: &str,
    db: &mut TraceDatabase,
    budget: RuntimeMemoryBudget,
    progress: &ParseProgress,
) -> EngineResult<IngestOutcome> {
    let started = Instant::now();
    progress
        .stage
        .store(ParseProgress::STAGE_DETECT, Ordering::Release);

    let probe = probe_fd(&file);
    progress
        .total_bytes
        .store(probe.st_size, Ordering::Release);

    let head = read_peek(&mut file, PEEK_HEADER_BYTES)?;
    if head.is_empty() {
        return Err(EngineError::CorruptTrace(format!(
            "Trace '{display_name}' is empty (0 bytes read)"
        )));
    }
    let format = detect_format(&head);
    let initial_mode = if probe.is_regular
        && probe.seekable
        && probe.st_size > 0
        && format == TraceFormat::PerfettoProtobuf
    {
        "mmap"
    } else {
        "stream"
    };

    log::info!(
        "Opening trace '{display_name}': st_size={} B, regular={}, seekable={}, mode={initial_mode}, format={}",
        probe.st_size,
        probe.is_regular,
        probe.seekable,
        format.as_str()
    );

    let mut sink = db.begin_ingest(budget)?;
    let mut format_label = format.as_str().to_string();
    let mut ingestion_mode = initial_mode.to_string();
    let mut packets_decoded: u64 = 0;
    let mut compressed_packets_inflated: u64 = 0;
    let mut packets_lost: i64 = 0;

    match format {
        TraceFormat::PerfettoProtobuf => {
            progress
                .stage
                .store(ParseProgress::STAGE_INGEST, Ordering::Release);
            let mut used_mmap = false;
            if probe.is_regular && probe.seekable && probe.st_size > 0 {
                // Rewind for mmap window access.
                let _ = file.seek(SeekFrom::Start(0));
                match try_stream_perfetto_mmap(&file, probe.st_size, budget, &mut sink, progress) {
                    Ok(Some(stats)) => {
                        used_mmap = true;
                        packets_lost = stats.packets_lost;
                        packets_decoded = stats.packets_decoded;
                        compressed_packets_inflated = stats.compressed_packets_inflated;
                    }
                    Ok(None) => {
                        // mmap unavailable on this FD (EINVAL/ENODEV/EACCES/ENOMEM) — stream cleanly instead.
                        log::warn!(
                            "mmap unavailable for '{display_name}'; falling back to BufReader streaming"
                        );
                    }
                    Err(e) => return Err(e),
                }
            }
            if !used_mmap {
                ingestion_mode = String::from("stream");
                let mut chained: Box<dyn Read> =
                    if probe.seekable && file.seek(SeekFrom::Start(0)).is_ok() {
                        Box::new(BufReader::with_capacity(256 * 1024, file))
                    } else {
                        Box::new(BufReader::with_capacity(
                            256 * 1024,
                            Cursor::new(head).chain(file),
                        ))
                    };
                let stats = stream_perfetto_reader(&mut *chained, budget, &mut sink, progress)?;
                packets_lost = stats.packets_lost;
                packets_decoded = stats.packets_decoded;
                compressed_packets_inflated = stats.compressed_packets_inflated;
            }
        }
        TraceFormat::PerfettoGzip => {
            progress
                .stage
                .store(ParseProgress::STAGE_DECOMPRESS, Ordering::Release);
            let chained = Cursor::new(head).chain(file);
            let gz = MultiGzDecoder::new(BufReader::with_capacity(256 * 1024, chained));
            let res = ingest_decompressed_stream(
                "gzip",
                Box::new(gz),
                budget,
                &mut sink,
                progress,
                1,
            )?;
            format_label = res.format_label;
            packets_lost = res.packets_lost;
            packets_decoded = res.packets_decoded;
            compressed_packets_inflated = res.compressed_packets_inflated;
        }
        TraceFormat::PerfettoZlib => {
            progress
                .stage
                .store(ParseProgress::STAGE_DECOMPRESS, Ordering::Release);
            let chained = Cursor::new(head).chain(file);
            let zl = ZlibDecoder::new(BufReader::with_capacity(256 * 1024, chained));
            let res = ingest_decompressed_stream(
                "zlib",
                Box::new(zl),
                budget,
                &mut sink,
                progress,
                1,
            )?;
            format_label = res.format_label;
            packets_lost = res.packets_lost;
            packets_decoded = res.packets_decoded;
            compressed_packets_inflated = res.compressed_packets_inflated;
        }
        TraceFormat::PerfettoZip => {
            progress
                .stage
                .store(ParseProgress::STAGE_DECOMPRESS, Ordering::Release);
            let res = ingest_zip_archive(
                file,
                head,
                &probe,
                display_name,
                budget,
                &mut sink,
                progress,
            )?;
            format_label = res.format_label;
            packets_lost = res.packets_lost;
            packets_decoded = res.packets_decoded;
            compressed_packets_inflated = res.compressed_packets_inflated;
        }
        TraceFormat::SystraceHtml => {
            progress
                .stage
                .store(ParseProgress::STAGE_INGEST, Ordering::Release);
            let reader = BufReader::with_capacity(256 * 1024, Cursor::new(head).chain(file));
            parse_systrace_or_ftrace(reader, true, &mut sink, progress)?;
        }
        TraceFormat::RawFtraceText => {
            progress
                .stage
                .store(ParseProgress::STAGE_INGEST, Ordering::Release);
            let reader = BufReader::with_capacity(256 * 1024, Cursor::new(head).chain(file));
            parse_systrace_or_ftrace(reader, false, &mut sink, progress)?;
        }
        TraceFormat::ChromeTraceJson => {
            progress
                .stage
                .store(ParseProgress::STAGE_INGEST, Ordering::Release);
            let max_json = (budget.total_ram_bytes / 16).min(256 * 1024 * 1024);
            let mut buf = Vec::with_capacity(
                if probe.st_size > 0 && probe.st_size <= max_json {
                    probe.st_size as usize
                } else {
                    1024 * 1024
                },
            );
            Cursor::new(head)
                .chain(file)
                .take(max_json.saturating_add(1))
                .read_to_end(&mut buf)?;
            if buf.len() as u64 > max_json {
                return Err(EngineError::CorruptTrace(format!(
                    "Chrome JSON trace exceeds safe in-memory cap ({max_json} B)"
                )));
            }
            parse_chrome_trace_json(&buf, &mut sink, progress)?;
            buf.clear();
            buf.shrink_to(0);
            drop(buf);
            crate::models::purge_allocator_pages();
        }
        TraceFormat::Unknown => {
            let preview_hex: String = head
                .iter()
                .take(16)
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            return Err(EngineError::CorruptTrace(format!(
                "Unrecognized trace format for '{display_name}' (header bytes: {preview_hex}). Expected Perfetto protobuf, gzip, zlib, zip, Systrace HTML, ftrace, or Chrome JSON."
            )));
        }
    }

    progress
        .stage
        .store(ParseProgress::STAGE_INDEX, Ordering::Release);
    crate::models::purge_allocator_pages();
    let summary = sink.finalize_with_meta(
        format,
        &format_label,
        &ingestion_mode,
        packets_decoded,
        compressed_packets_inflated,
        probe.st_size.max(progress.bytes_read.load(Ordering::Relaxed)),
        packets_lost,
    )?;
    crate::viewport_bridge::clear_track_order_cache();
    crate::models::purge_allocator_pages();

    let bytes_read = progress.bytes_read.load(Ordering::Relaxed);
    progress
        .rss_bytes
        .store(read_self_rss_bytes(budget.page_size), Ordering::Release);
    progress
        .slices_ingested
        .store(summary.slice_count.max(0) as u64, Ordering::Release);
    progress
        .sched_ingested
        .store(summary.sched_count.max(0) as u64, Ordering::Release);
    progress
        .tracks_ingested
        .store(summary.track_count.max(0) as u64, Ordering::Release);
    progress
        .min_ts_ns
        .store(summary.start_ts_ns, Ordering::Release);
    progress
        .max_ts_ns
        .store(summary.end_ts_ns, Ordering::Release);

    let dur_s = (summary.end_ts_ns.saturating_sub(summary.start_ts_ns)).max(0) as f64
        / 1_000_000_000.0;
    log::info!(
        "Ingested '{display_name}': bounds={}..{} (dur={dur_s:.2}s) tracks={} slices={} sched={} counters={} frames={} logs={}",
        summary.start_ts_ns,
        summary.end_ts_ns,
        summary.track_count,
        summary.slice_count,
        summary.sched_count,
        summary.counter_count,
        summary.frame_count,
        summary.log_count
    );

    Ok(IngestOutcome {
        summary,
        format_label,
        ingestion_mode,
        st_size_bytes: probe.st_size,
        bytes_read,
        packets_decoded,
        compressed_packets_inflated,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

struct StreamStats {
    format_label: String,
    packets_lost: i64,
    packets_decoded: u64,
    compressed_packets_inflated: u64,
}

fn ingest_decompressed_stream(
    wrapper: &str,
    mut reader: Box<dyn Read>,
    budget: RuntimeMemoryBudget,
    sink: &mut IngestSink<'_>,
    progress: &ParseProgress,
    depth: u8,
) -> EngineResult<StreamStats> {
    if depth > MAX_DECOMPRESS_DEPTH {
        return Err(EngineError::CorruptTrace(format!(
            "Nested compression depth exceeded safety limit ({MAX_DECOMPRESS_DEPTH}) at '{wrapper}'"
        )));
    }
    let inner_head = read_peek(&mut *reader, PEEK_HEADER_BYTES)?;
    if inner_head.is_empty() {
        return Err(EngineError::CorruptTrace(format!(
            "{wrapper} stream decompressed to 0 bytes"
        )));
    }
    let inner_fmt = detect_format(&inner_head);
    let label = format!("{wrapper}->{}", inner_fmt.as_str());
    log::info!("Decompressed {wrapper} header detected inner format={label} (depth={depth})");

    let mut combined = Cursor::new(inner_head).chain(reader);
    match inner_fmt {
        TraceFormat::PerfettoGzip => {
            if depth >= MAX_DECOMPRESS_DEPTH {
                return Err(EngineError::CorruptTrace(format!(
                    "Nested gzip compression depth exceeded safety limit ({MAX_DECOMPRESS_DEPTH})"
                )));
            }
            progress
                .stage
                .store(ParseProgress::STAGE_DECOMPRESS, Ordering::Release);
            let gz = MultiGzDecoder::new(BufReader::with_capacity(256 * 1024, combined));
            ingest_decompressed_stream(
                "gzip_nested",
                Box::new(gz),
                budget,
                sink,
                progress,
                depth.saturating_add(1),
            )
        }
        TraceFormat::PerfettoZlib => {
            if depth >= MAX_DECOMPRESS_DEPTH {
                return Err(EngineError::CorruptTrace(format!(
                    "Nested zlib compression depth exceeded safety limit ({MAX_DECOMPRESS_DEPTH})"
                )));
            }
            progress
                .stage
                .store(ParseProgress::STAGE_DECOMPRESS, Ordering::Release);
            let zl = ZlibDecoder::new(BufReader::with_capacity(256 * 1024, combined));
            ingest_decompressed_stream(
                "zlib_nested",
                Box::new(zl),
                budget,
                sink,
                progress,
                depth.saturating_add(1),
            )
        }
        TraceFormat::SystraceHtml => {
            progress
                .stage
                .store(ParseProgress::STAGE_INGEST, Ordering::Release);
            parse_systrace_or_ftrace(
                BufReader::with_capacity(256 * 1024, combined),
                true,
                sink,
                progress,
            )?;
            Ok(StreamStats {
                format_label: label,
                packets_lost: 0,
                packets_decoded: 0,
                compressed_packets_inflated: 0,
            })
        }
        TraceFormat::RawFtraceText => {
            progress
                .stage
                .store(ParseProgress::STAGE_INGEST, Ordering::Release);
            parse_systrace_or_ftrace(
                BufReader::with_capacity(256 * 1024, combined),
                false,
                sink,
                progress,
            )?;
            Ok(StreamStats {
                format_label: label,
                packets_lost: 0,
                packets_decoded: 0,
                compressed_packets_inflated: 0,
            })
        }
        TraceFormat::ChromeTraceJson => {
            progress
                .stage
                .store(ParseProgress::STAGE_INGEST, Ordering::Release);
            let max_json = (budget.total_ram_bytes / 16).min(256 * 1024 * 1024);
            let mut buf = Vec::new();
            combined
                .take(max_json.saturating_add(1))
                .read_to_end(&mut buf)?;
            if buf.len() as u64 > max_json {
                return Err(EngineError::CorruptTrace(format!(
                    "Decompressed Chrome JSON exceeds safe in-memory cap ({max_json} B)"
                )));
            }
            parse_chrome_trace_json(&buf, sink, progress)?;
            Ok(StreamStats {
                format_label: label,
                packets_lost: 0,
                packets_decoded: 0,
                compressed_packets_inflated: 0,
            })
        }
        TraceFormat::PerfettoProtobuf | TraceFormat::PerfettoZip | TraceFormat::Unknown => {
            progress
                .stage
                .store(ParseProgress::STAGE_INGEST, Ordering::Release);
            // Even when inner magic is non-canonical, attempt Perfetto packet framing.
            let mut s = stream_perfetto_reader(&mut combined, budget, sink, progress)?;
            s.format_label = label;
            Ok(s)
        }
    }
}

/// Minimal pure-Rust ZIP entry locator supporting Android Bugreports and exported trace archives.
struct ZipCandidate {
    name: String,
    local_header_offset: u64,
    comp_method: u16,
    comp_size: u64,
    uncomp_size: u64,
    encrypted: bool,
}

fn score_zip_entry(name: &str) -> u8 {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".perfetto-trace") || lower.ends_with(".pftrace") {
        5
    } else if lower.ends_with(".perfetto-trace.gz") || lower.ends_with(".pftrace.gz") {
        4
    } else if lower.ends_with(".pb") || lower.contains("perfetto") {
        3
    } else if lower.ends_with(".systrace") || lower.ends_with(".html") {
        2
    } else if lower.ends_with(".json") {
        1
    } else {
        0
    }
}

fn read_u16_le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn read_u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn find_zip_entry_central_dir(file: &mut File, file_size: u64) -> Option<ZipCandidate> {
    if file_size < 22 {
        return None;
    }
    let tail_len = file_size.min(65536 + 22);
    let tail_start = file_size.saturating_sub(tail_len);
    file.seek(SeekFrom::Start(tail_start)).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail).ok()?;
    if tail.len() < 22 {
        return None;
    }

    // Locate EOCD signature `PK\x05\x06`.
    let eocd_pos = (0..=tail.len() - 22)
        .rev()
        .find(|&i| &tail[i..i + 4] == b"PK\x05\x06")?;
    let cd_size = read_u32_le(&tail, eocd_pos + 12) as u64;
    let cd_offset = read_u32_le(&tail, eocd_pos + 16) as u64;
    if cd_offset == 0xFFFF_FFFF || cd_size == 0xFFFF_FFFF || cd_size > 32 * 1024 * 1024 {
        return None;
    }
    file.seek(SeekFrom::Start(cd_offset)).ok()?;
    let mut cd = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd).ok()?;

    let mut pos = 0usize;
    let mut best: Option<(u8, u64, ZipCandidate)> = None;
    while pos.saturating_add(46) <= cd.len() && &cd[pos..pos + 4] == b"PK\x01\x02" {
        let flags = read_u16_le(&cd, pos + 8);
        let method = read_u16_le(&cd, pos + 10);
        let comp_size = read_u32_le(&cd, pos + 20) as u64;
        let uncomp_size = read_u32_le(&cd, pos + 24) as u64;
        let name_len = read_u16_le(&cd, pos + 28) as usize;
        let extra_len = read_u16_le(&cd, pos + 30) as usize;
        let comment_len = read_u16_le(&cd, pos + 32) as usize;
        let lfh_off = read_u32_le(&cd, pos + 42) as u64;

        let name_end = pos.saturating_add(46).saturating_add(name_len);
        if name_end > cd.len() {
            break;
        }
        let name = String::from_utf8_lossy(&cd[pos + 46..name_end]).into_owned();
        pos = name_end.saturating_add(extra_len).saturating_add(comment_len);

        if name.ends_with('/') {
            continue;
        }
        let score = score_zip_entry(&name);
        let size_rank = uncomp_size.max(comp_size);
        let cand = ZipCandidate {
            name,
            local_header_offset: lfh_off,
            comp_method: method,
            comp_size,
            uncomp_size,
            encrypted: (flags & 1) != 0,
        };
        let replace = match &best {
            None => true,
            Some((bs, bz, _)) => score > *bs || (score == *bs && size_rank > *bz),
        };
        if replace {
            best = Some((score, size_rank, cand));
        }
    }
    best.map(|(_, _, c)| c)
}

fn ingest_zip_archive(
    mut file: File,
    head: Vec<u8>,
    probe: &FileProbe,
    display_name: &str,
    budget: RuntimeMemoryBudget,
    sink: &mut IngestSink<'_>,
    progress: &ParseProgress,
) -> EngineResult<StreamStats> {
    if probe.seekable && probe.st_size > 0 {
        if let Some(entry) = find_zip_entry_central_dir(&mut file, probe.st_size) {
            if entry.encrypted {
                return Err(EngineError::CorruptTrace(format!(
                    "ZIP entry '{}' inside '{display_name}' is encrypted; please export an unencrypted trace",
                    entry.name
                )));
            }
            file.seek(SeekFrom::Start(entry.local_header_offset))?;
            let mut lfh = [0u8; 30];
            file.read_exact(&mut lfh)?;
            if &lfh[0..4] != b"PK\x03\x04" {
                return Err(EngineError::CorruptTrace(
                    "Invalid ZIP local file header".into(),
                ));
            }
            let name_len = read_u16_le(&lfh, 26) as u64;
            let extra_len = read_u16_le(&lfh, 28) as u64;
            file.seek(SeekFrom::Current((name_len + extra_len) as i64))?;

            log::info!(
                "ZIP '{display_name}': selected entry '{}' method={} comp={} B uncomp={} B",
                entry.name,
                entry.comp_method,
                entry.comp_size,
                entry.uncomp_size
            );
            let bounded = file.take(if entry.comp_size > 0 {
                entry.comp_size
            } else {
                probe.st_size
            });
            return match entry.comp_method {
                0 => ingest_decompressed_stream("zip", Box::new(bounded), budget, sink, progress, 1),
                8 => {
                    let inf = DeflateDecoder::new(BufReader::with_capacity(256 * 1024, bounded));
                    ingest_decompressed_stream("zip", Box::new(inf), budget, sink, progress, 1)
                }
                other => Err(EngineError::CorruptTrace(format!(
                    "Unsupported ZIP compression method {other} for entry '{}'",
                    entry.name
                ))),
            };
        }
    }

    // Fallback for non-seekable ZIP streams: parse first Local File Header directly.
    let mut reader = Cursor::new(head).chain(file);
    let mut lfh = [0u8; 30];
    reader.read_exact(&mut lfh)?;
    if &lfh[0..4] != b"PK\x03\x04" {
        return Err(EngineError::CorruptTrace(
            "Invalid ZIP archive header (no readable trace entry found)".into(),
        ));
    }
    let flags = read_u16_le(&lfh, 6);
    if (flags & 1) != 0 {
        return Err(EngineError::CorruptTrace(format!(
            "ZIP archive '{display_name}' is encrypted; please export an unencrypted trace"
        )));
    }
    let method = read_u16_le(&lfh, 8);
    let comp_size = read_u32_le(&lfh, 18) as u64;
    let name_len = read_u16_le(&lfh, 26) as usize;
    let extra_len = read_u16_le(&lfh, 28) as usize;
    let mut skip = vec![0u8; name_len + extra_len];
    reader.read_exact(&mut skip)?;
    let bounded: Box<dyn Read> = if comp_size > 0 && (flags & 0x08) == 0 {
        Box::new(reader.take(comp_size))
    } else {
        Box::new(reader)
    };
    match method {
        0 => ingest_decompressed_stream("zip", bounded, budget, sink, progress, 1),
        8 => ingest_decompressed_stream(
            "zip",
            Box::new(DeflateDecoder::new(BufReader::with_capacity(
                256 * 1024,
                bounded,
            ))),
            budget,
            sink,
            progress,
            1,
        ),
        other => Err(EngineError::CorruptTrace(format!(
            "Unsupported ZIP compression method {other} in '{display_name}'"
        ))),
    }
}

/// Full-file read-only sequential `mmap` parser with periodic 16 MiB page-aligned
/// `MADV_DONTNEED` eviction on already-consumed prefixes (zero cross-chunk packet splits!).
/// Returns `Ok(None)` if the OS rejects `mmap` (e.g. FUSE/virtual SAF FD returning
/// `EINVAL`/`ENODEV`/`EACCES`/`ENOMEM`) or file size exceeds addressable `usize` so the caller
/// transparently falls back to `BufReader`.
fn try_stream_perfetto_mmap(
    file: &File,
    file_size: u64,
    budget: RuntimeMemoryBudget,
    sink: &mut IngestSink<'_>,
    progress: &ParseProgress,
) -> EngineResult<Option<StreamStats>> {
    if file_size == 0 || file_size > (usize::MAX as u64) {
        return Ok(None);
    }
    let map_len = file_size as usize;

    // SAFETY: Read-only mmap on valid immutable regular file descriptor covering [0, file_size].
    let mmap = match unsafe { MmapOptions::new().len(map_len).map(file) } {
        Ok(m) => m,
        Err(e) => {
            log::warn!("Full-file mmap failed ({e}); switching to stream reader");
            return Ok(None);
        }
    };

    // Hint kernel for linear read-ahead across the whole trace.
    unsafe {
        let _ = libc::madvise(
            mmap.as_ptr() as *mut libc::c_void,
            mmap.len(),
            libc::MADV_SEQUENTIAL,
        );
    }

    let data: &[u8] = &mmap[..];
    let mut decoder = PerfettoDecoder::new();
    let mut cursor: usize = 0;
    let mut last_evicted: usize = 0;
    let mut iter_count: u64 = 0;
    let mut malformed_skipped: u64 = 0;
    let mut resync_bytes: u64 = 0;

    while cursor < data.len() {
        if (iter_count & 0x0FFF) == 0 {
            if progress.is_cancelled() {
                unsafe {
                    let _ = libc::madvise(
                        mmap.as_ptr() as *mut libc::c_void,
                        mmap.len(),
                        libc::MADV_DONTNEED,
                    );
                }
                return Err(EngineError::Cancelled);
            }
            if cursor.saturating_sub(last_evicted) >= MMAP_EVICT_CHUNK_BYTES {
                let evict_end = budget.align_down(cursor as u64) as usize;
                if evict_end > last_evicted {
                    // SAFETY: `last_evicted < evict_end <= mmap.len()`, page-aligned via runtime `sysconf(_SC_PAGESIZE)`.
                    unsafe {
                        let _ = libc::madvise(
                            mmap.as_ptr().add(last_evicted) as *mut libc::c_void,
                            evict_end - last_evicted,
                            libc::MADV_DONTNEED,
                        );
                    }
                    last_evicted = evict_end;
                }
            }
            progress
                .bytes_read
                .store(cursor as u64, Ordering::Relaxed);
            progress
                .rss_bytes
                .store(read_self_rss_bytes(budget.page_size), Ordering::Relaxed);
            sink.flush_if_needed()?;
        }
        iter_count = iter_count.saturating_add(1);

        match peek_trace_packet_frame(&data[cursor..]) {
            Ok(Some((start, end))) => {
                decode_packet_tolerant(
                    &mut decoder,
                    &data[cursor + start..cursor + end],
                    sink,
                    progress,
                    &mut malformed_skipped,
                )?;
                cursor = cursor.saturating_add(end);
            }
            Ok(None) => {
                let rem = data.len().saturating_sub(cursor);
                if rem > 0 {
                    log::warn!("mmap ingestion stopped at truncated trailing packet ({rem} B remaining)");
                }
                break;
            }
            Err(_) => {
                // O(N) jump directly to next `0x0A` top-level `Trace.packet` tag candidate.
                match find_next_packet_tag(data, cursor.saturating_add(1)) {
                    Some(next) => {
                        resync_bytes = resync_bytes.saturating_add((next - cursor) as u64);
                        cursor = next;
                    }
                    None => {
                        resync_bytes = resync_bytes.saturating_add((data.len() - cursor) as u64);
                        break;
                    }
                }
            }
        }
    }

    // Release any remaining file-backed pages from app RSS before dropping mapping.
    if last_evicted < mmap.len() {
        unsafe {
            let _ = libc::madvise(
                mmap.as_ptr().add(last_evicted) as *mut libc::c_void,
                mmap.len() - last_evicted,
                libc::MADV_DONTNEED,
            );
        }
    }
    drop(mmap);

    progress
        .bytes_read
        .store(file_size, Ordering::Relaxed);
    progress
        .rss_bytes
        .store(read_self_rss_bytes(budget.page_size), Ordering::Relaxed);

    decoder.finish(sink)?;
    let stats = StreamStats {
        format_label: TraceFormat::PerfettoProtobuf.as_str().to_string(),
        packets_lost: decoder.packets_lost,
        packets_decoded: decoder.packets_decoded,
        compressed_packets_inflated: decoder.compressed_packets_inflated,
    };
    drop(decoder);
    sink.flush_all()?;
    crate::models::purge_allocator_pages();
    if resync_bytes > 0 || malformed_skipped > 0 {
        log::warn!(
            "mmap ingestion recovered from {malformed_skipped} malformed packets / {resync_bytes} resync bytes"
        );
    }
    Ok(Some(stats))
}

/// Streams a Perfetto protobuf trace from any `Read` source (SAF pipe, FUSE stream, gzip, zlib, zip).
fn stream_perfetto_reader(
    reader: &mut dyn Read,
    budget: RuntimeMemoryBudget,
    sink: &mut IngestSink<'_>,
    progress: &ParseProgress,
) -> EngineResult<StreamStats> {
    let mut decoder = PerfettoDecoder::new();
    let mut staging = vec![0u8; 512 * 1024];
    let mut carry: Vec<u8> = Vec::with_capacity(1024 * 1024);
    let mut malformed_skipped: u64 = 0;
    let mut resync_bytes: u64 = 0;

    loop {
        if progress.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let n = match reader.read(&mut staging) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(EngineError::Io(e)),
        };
        carry.extend_from_slice(&staging[..n]);
        let mut cursor = 0usize;
        while cursor < carry.len() {
            match peek_trace_packet_frame(&carry[cursor..]) {
                Ok(Some((start, end))) => {
                    decode_packet_tolerant(
                        &mut decoder,
                        &carry[cursor + start..cursor + end],
                        sink,
                        progress,
                        &mut malformed_skipped,
                    )?;
                    cursor += end;
                }
                Ok(None) => break,
                Err(_) => match find_next_packet_tag(&carry, cursor.saturating_add(1)) {
                    Some(next) => {
                        resync_bytes = resync_bytes.saturating_add((next - cursor) as u64);
                        cursor = next;
                    }
                    None => {
                        resync_bytes = resync_bytes.saturating_add((carry.len() - cursor) as u64);
                        cursor = carry.len();
                    }
                },
            }
        }
        if cursor > 0 {
            carry.drain(..cursor);
        }
        progress.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
        progress
            .rss_bytes
            .store(read_self_rss_bytes(budget.page_size), Ordering::Relaxed);
        sink.flush_if_needed()?;

        if carry.len() > MAX_STREAM_CARRY_BYTES {
            return Err(EngineError::CorruptTrace(format!(
                "Streaming trace packet exceeded {MAX_STREAM_CARRY_BYTES} B safety cap"
            )));
        }
    }

    staging.clear();
    staging.shrink_to(0);
    drop(staging);
    carry.clear();
    carry.shrink_to(0);
    drop(carry);
    decoder.finish(sink)?;
    let stats = StreamStats {
        format_label: TraceFormat::PerfettoProtobuf.as_str().to_string(),
        packets_lost: decoder.packets_lost,
        packets_decoded: decoder.packets_decoded,
        compressed_packets_inflated: decoder.compressed_packets_inflated,
    };
    drop(decoder);
    sink.flush_all()?;
    crate::models::purge_allocator_pages();
    if resync_bytes > 0 || malformed_skipped > 0 {
        log::warn!(
            "stream ingestion recovered from {malformed_skipped} malformed packets / {resync_bytes} resync bytes"
        );
    }
    Ok(stats)
}

fn decode_packet_tolerant(
    decoder: &mut PerfettoDecoder,
    payload: &[u8],
    sink: &mut IngestSink<'_>,
    progress: &ParseProgress,
    malformed_skipped: &mut u64,
) -> EngineResult<()> {
    match decoder.decode_packet(payload, sink, progress) {
        Ok(()) => Ok(()),
        Err(EngineError::CorruptTrace(msg)) => {
            *malformed_skipped = malformed_skipped.saturating_add(1);
            if *malformed_skipped <= 10 {
                log::warn!("Skipped malformed TracePacket ({} B): {msg}", payload.len());
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}
