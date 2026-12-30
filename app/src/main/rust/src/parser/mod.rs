pub mod fallback_formats;
pub mod perfetto_decoder;
pub mod proto_wire;

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::os::unix::io::FromRawFd;
use std::path::Path;
use std::sync::atomic::Ordering;

use flate2::read::MultiGzDecoder;
use memmap2::MmapOptions;

use crate::db::{IngestSink, TraceDatabase};
use crate::models::{
    read_self_rss_bytes, EngineError, EngineResult, ParseProgress, RuntimeMemoryBudget,
    TraceFormat, TraceSummary,
};
use crate::parser::fallback_formats::{parse_chrome_trace_json, parse_systrace_or_ftrace};
use crate::parser::perfetto_decoder::PerfettoDecoder;
use crate::parser::proto_wire::peek_trace_packet_frame;

/// Detect trace format strictly from magic/header bytes (never trusting file extension alone).
pub fn detect_format(head: &[u8]) -> TraceFormat {
    if head.len() >= 2 && head[0] == 0x1F && head[1] == 0x8B {
        return TraceFormat::PerfettoGzip;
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
    if lower.starts_with("<!doctype html") || lower.starts_with("<html") || lower.contains("trace-data") {
        return TraceFormat::SystraceHtml;
    }
    if preview.starts_with("# tracer:") || preview.contains("tracing_mark_write:") || preview.contains("sched_switch:") {
        return TraceFormat::RawFtraceText;
    }
    // Top-level Perfetto `Trace { repeated TracePacket packet = 1; }` begins with field 1, wire 2 (`0x0A`).
    if head[0] == 0x0A {
        return TraceFormat::PerfettoProtobuf;
    }
    TraceFormat::Unknown
}

/// Ingest a trace from a detached POSIX FD (transferred from Android SAF `ParcelFileDescriptor`).
pub fn ingest_from_fd(
    fd: i32,
    db: &mut TraceDatabase,
    budget: RuntimeMemoryBudget,
    progress: &ParseProgress,
) -> EngineResult<TraceSummary> {
    if fd < 0 {
        return Err(EngineError::InvalidFd(fd));
    }
    // SAFETY: Caller explicitly detached the FD ownership from Android ParcelFileDescriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    ingest_file(file, db, budget, progress)
}

/// Ingest a trace from a local filesystem path.
pub fn ingest_from_path(
    path: &Path,
    db: &mut TraceDatabase,
    budget: RuntimeMemoryBudget,
    progress: &ParseProgress,
) -> EngineResult<TraceSummary> {
    let file = File::open(path)?;
    ingest_file(file, db, budget, progress)
}

fn ingest_file(
    mut file: File,
    db: &mut TraceDatabase,
    budget: RuntimeMemoryBudget,
    progress: &ParseProgress,
) -> EngineResult<TraceSummary> {
    let file_size = file.metadata()?.len();
    progress.total_bytes.store(file_size, Ordering::Release);
    progress.stage.store(ParseProgress::STAGE_DETECT, Ordering::Release);

    let mut head = [0u8; 512];
    let n = file.read(&mut head)?;
    let format = detect_format(&head[..n]);
    file.seek(SeekFrom::Start(0))?;

    let mut sink = db.begin_ingest(budget)?;
    let packets_lost = match format {
        TraceFormat::PerfettoProtobuf => {
            progress.stage.store(ParseProgress::STAGE_INGEST, Ordering::Release);
            stream_perfetto_mmap(&file, file_size, budget, &mut sink, progress)?
        }
        TraceFormat::PerfettoGzip => {
            progress.stage.store(ParseProgress::STAGE_DECOMPRESS, Ordering::Release);
            stream_perfetto_gzip(&file, budget, &mut sink, progress)?
        }
        TraceFormat::SystraceHtml => {
            progress.stage.store(ParseProgress::STAGE_INGEST, Ordering::Release);
            let reader = BufReader::with_capacity(256 * 1024, &file);
            parse_systrace_or_ftrace(reader, true, &mut sink, progress)?;
            0
        }
        TraceFormat::RawFtraceText => {
            progress.stage.store(ParseProgress::STAGE_INGEST, Ordering::Release);
            let reader = BufReader::with_capacity(256 * 1024, &file);
            parse_systrace_or_ftrace(reader, false, &mut sink, progress)?;
            0
        }
        TraceFormat::ChromeTraceJson => {
            progress.stage.store(ParseProgress::STAGE_INGEST, Ordering::Release);
            // Cap direct JSON load conservatively based on RAM to prevent OOM on Android 17.
            let max_json = (budget.total_ram_bytes / 16).min(256 * 1024 * 1024);
            if file_size > max_json {
                return Err(EngineError::CorruptTrace(format!(
                    "Chrome JSON trace ({file_size} B) exceeds safe in-memory cap ({max_json} B)"
                )));
            }
            let mut buf = Vec::with_capacity(file_size as usize);
            file.read_to_end(&mut buf)?;
            parse_chrome_trace_json(&buf, &mut sink, progress)?;
            0
        }
        TraceFormat::Unknown => {
            return Err(EngineError::CorruptTrace(
                "Unrecognized trace format (expected Perfetto protobuf, .gz, Systrace HTML, ftrace, or Chrome JSON)".into(),
            ));
        }
    };

    progress.stage.store(ParseProgress::STAGE_INDEX, Ordering::Release);
    let summary = sink.finalize(format, file_size, packets_lost)?;
    progress.rss_bytes.store(read_self_rss_bytes(budget.page_size), Ordering::Release);
    progress.slices_ingested.store(summary.slice_count.max(0) as u64, Ordering::Release);
    Ok(summary)
}

/// Streams a raw `.perfetto-trace` through page-aligned `mmap` windows using
/// `MADV_SEQUENTIAL` during parsing and immediately evicting consumed pages via `MADV_DONTNEED`.
fn stream_perfetto_mmap(
    file: &File,
    file_size: u64,
    budget: RuntimeMemoryBudget,
    sink: &mut IngestSink<'_>,
    progress: &ParseProgress,
) -> EngineResult<i64> {
    let mut decoder = PerfettoDecoder::new();
    let mut carry: Vec<u8> = Vec::new();
    let mut offset: u64 = 0;

    while offset < file_size {
        if progress.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let aligned_off = budget.align_down(offset);
        let skip_in_map = (offset - aligned_off) as usize;
        let remaining = file_size - aligned_off;
        let map_len = (remaining as usize).min(budget.mmap_window_bytes);

        // SAFETY: Read-only mmap on valid immutable file descriptor within [0, file_size].
        let mmap = unsafe {
            MmapOptions::new()
                .offset(aligned_off)
                .len(map_len)
                .map(file)?
        };

        // Hint kernel for linear read-ahead across trace window.
        unsafe {
            let _ = libc::madvise(
                mmap.as_ptr() as *mut libc::c_void,
                mmap.len(),
                libc::MADV_SEQUENTIAL,
            );
        }

        let chunk = &mmap[skip_in_map..];
        let mut cursor = 0usize;

        if !carry.is_empty() {
            // Append bytes until the carried packet frame completes.
            while !carry.is_empty() && cursor < chunk.len() {
                let take = (chunk.len() - cursor).min(1024 * 1024);
                carry.extend_from_slice(&chunk[cursor..cursor + take]);
                cursor += take;

                match peek_trace_packet_frame(&carry) {
                    Ok(Some((start, end))) => {
                        decoder.decode_packet(&carry[start..end], sink, progress)?;
                        carry.drain(..end);
                        break;
                    }
                    Ok(None) => continue,
                    Err(_) => {
                        carry.clear();
                        break;
                    }
                }
            }
            // Drain any remaining complete packets already inside carry.
            while !carry.is_empty() {
                match peek_trace_packet_frame(&carry) {
                    Ok(Some((start, end))) => {
                        decoder.decode_packet(&carry[start..end], sink, progress)?;
                        carry.drain(..end);
                    }
                    _ => break,
                }
            }
        }

        while cursor < chunk.len() {
            match peek_trace_packet_frame(&chunk[cursor..]) {
                Ok(Some((start, end))) => {
                    decoder.decode_packet(&chunk[cursor + start..cursor + end], sink, progress)?;
                    cursor += end;
                }
                Ok(None) => {
                    carry.extend_from_slice(&chunk[cursor..]);
                    cursor = chunk.len();
                }
                Err(_) => {
                    // Resync gently on unexpected trailing padding bytes.
                    cursor += 1;
                }
            }
        }

        // Immediately release ingested file-backed pages from app RSS.
        unsafe {
            let _ = libc::madvise(
                mmap.as_ptr() as *mut libc::c_void,
                mmap.len(),
                libc::MADV_DONTNEED,
            );
        }
        drop(mmap);

        offset = aligned_off.saturating_add(map_len as u64);
        progress.bytes_read.store(offset.min(file_size), Ordering::Relaxed);
        progress.rss_bytes.store(read_self_rss_bytes(budget.page_size), Ordering::Relaxed);
        sink.flush_if_needed()?;
    }

    decoder.finish(sink)?;
    sink.flush_all()?;
    Ok(decoder.packets_lost)
}

/// Streams a gzip-compressed `.perfetto-trace.gz` without buffering the whole archive in RAM.
fn stream_perfetto_gzip(
    file: &File,
    budget: RuntimeMemoryBudget,
    sink: &mut IngestSink<'_>,
    progress: &ParseProgress,
) -> EngineResult<i64> {
    let mut decoder = PerfettoDecoder::new();
    let mut gz = MultiGzDecoder::new(BufReader::with_capacity(256 * 1024, file));
    let mut staging = vec![0u8; 512 * 1024];
    let mut carry: Vec<u8> = Vec::with_capacity(1024 * 1024);

    loop {
        if progress.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let n = gz.read(&mut staging)?;
        if n == 0 {
            break;
        }
        carry.extend_from_slice(&staging[..n]);
        let mut cursor = 0usize;
        while cursor < carry.len() {
            match peek_trace_packet_frame(&carry[cursor..]) {
                Ok(Some((start, end))) => {
                    decoder.decode_packet(&carry[cursor + start..cursor + end], sink, progress)?;
                    cursor += end;
                }
                Ok(None) => break,
                Err(_) => cursor += 1,
            }
        }
        if cursor > 0 {
            carry.drain(..cursor);
        }
        progress.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
        progress.rss_bytes.store(read_self_rss_bytes(budget.page_size), Ordering::Relaxed);
        sink.flush_if_needed()?;

        // Bound carry buffer growth on corrupted archives.
        if carry.len() > budget.mmap_window_bytes {
            return Err(EngineError::CorruptTrace(
                "Gzipped trace packet exceeds streaming window limit".into(),
            ));
        }
    }

    decoder.finish(sink)?;
    sink.flush_all()?;
    Ok(decoder.packets_lost)
}
