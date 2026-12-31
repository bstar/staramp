//! One independent descriptor per request. No player or session state.
use std::ffi::CString;
use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};

use http_body_util::Either;
use hyper::body::{Bytes, Frame};
use hyper::header::{HeaderMap, ACCEPT, IF_RANGE, RANGE};
use serde_json::json;
use tokio::sync::mpsc;

use super::{json_response, response, Connection, Failure, Reply, MISSING, UNAVAILABLE};
use crate::media::catalog::Source;
use crate::vfs::Media;

const WAV: &str = "audio/wav";
const UNACCEPTABLE: Failure = (406, "not_acceptable");

impl Source {
    fn open(&self) -> Option<(File, Metadata)> {
        if !crate::playlist::uri::is_library_relative(&self.rel) {
            return None;
        }
        // Resolve every component relative to an open directory. A concurrent
        // symlink swap must not redirect the stream outside the music root.
        let mut file = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(self.root.as_path())
            .ok()?;
        let mut parts = self.rel.split('/').peekable();
        while let Some(part) = parts.next() {
            let name = CString::new(part).ok()?;
            let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
            if parts.peek().is_some() {
                flags |= libc::O_DIRECTORY;
            }
            // SAFETY: the directory descriptor and terminated name stay live
            // across openat. A successful call returns a new owned descriptor.
            let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                return None;
            }
            file = unsafe { File::from_raw_fd(fd) };
        }
        let meta = file.metadata().ok()?;
        let modified = meta.mtime() as i128 * 1_000_000_000 + meta.mtime_nsec() as i128;
        (meta.is_file() && meta.size() == self.size as u64 && modified == self.modified as i128)
            .then_some((file, meta))
    }

    fn original(&self) -> Option<&'static str> {
        // A CUE ID never grants the complete disc image.
        if self.span.is_some() {
            return None;
        }
        match Path::new(&self.rel)
            .extension()?
            .to_str()?
            .to_ascii_lowercase()
            .as_str()
        {
            "mp3" => Some("audio/mpeg"),
            "aac" => Some("audio/aac"),
            "m4a" | "m4b" | "mp4" => Some("audio/mp4"),
            "flac" => Some("audio/flac"),
            "wav" | "wave" => Some(WAV),
            _ => None,
        }
    }
}

// Most specific media range wins, including an explicit q=0 exclusion.
fn quality(headers: &HeaderMap, mime: &str) -> f32 {
    if !headers.contains_key(ACCEPT) {
        return 1.0;
    }
    let mut best = (0, 0.0);
    for value in headers.get_all(ACCEPT) {
        for entry in value.to_str().unwrap_or_default().split(',') {
            let mut fields = entry.split(';').map(str::trim);
            let specificity = match fields.next().unwrap() {
                s if s.eq_ignore_ascii_case(mime) => 3,
                s if s.eq_ignore_ascii_case("audio/*") => 2,
                "*/*" => 1,
                _ => continue,
            };
            let mut weight = 1.0;
            for field in fields {
                match field.split_once('=') {
                    Some((k, v)) if k.trim().eq_ignore_ascii_case("q") => {
                        weight = v
                            .trim()
                            .parse::<f32>()
                            .ok()
                            .filter(|q| (0.0..=1.0).contains(q))
                            .unwrap_or(0.0);
                    }
                    _ => {
                        weight = 0.0;
                        break;
                    }
                }
            }
            if (specificity, weight) > best {
                best = (specificity, weight);
            }
        }
    }
    best.1
}

fn interval(headers: &HeaderMap, tag: &str, len: u64) -> Result<Option<(u64, u64)>, ()> {
    let mut ranges = headers.get_all(RANGE).iter();
    let Some(range) = ranges.next() else {
        return Ok(None);
    };
    let mut validators = headers.get_all(IF_RANGE).iter();
    if validators.next().is_some_and(|v| v != tag) || validators.next().is_some() {
        return Ok(None);
    }
    if ranges.next().is_some() || len == 0 {
        return Err(());
    }
    let (unit, spec) = range.to_str().map_err(|_| ())?.split_once('=').ok_or(())?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return Err(());
    }
    let (first, last) = spec.split_once('-').ok_or(())?;
    let parse = |s: &str| {
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        s.parse::<u64>().map_err(|_| ())
    };
    let (start, end) = if first.is_empty() {
        (len.saturating_sub(parse(last)?), len - 1)
    } else {
        (
            parse(first)?,
            if last.is_empty() {
                len - 1
            } else {
                parse(last)?.min(len - 1)
            },
        )
    };
    (start <= end).then_some(Some((start, end))).ok_or(())
}

pub(in crate::media) struct Body {
    receiver: mpsc::Receiver<io::Result<Bytes>>,
    slot: Arc<Connection>,
}

impl hyper::body::Body for Body {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        self.receiver.poll_recv(cx).map(|item| {
            self.slot.progress();
            item.map(|result| result.map(Frame::data))
        })
    }
}

fn transfer(mut file: File, mut left: u64, slot: Arc<Connection>) -> Body {
    let (sender, receiver) = mpsc::channel(1);
    let lease = slot.clone();
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        while left > 0 && !sender.is_closed() {
            let mut chunk = vec![0; left.min(64 * 1024) as usize];
            if let Err(error) = file.read_exact(&mut chunk) {
                let _ = sender.blocking_send(Err(error));
                break;
            }
            left -= chunk.len() as u64;
            if sender.blocking_send(Ok(Bytes::from(chunk))).is_err() {
                break;
            }
        }
    });
    Body { receiver, slot }
}

pub(super) fn serve(
    source: &Source,
    id: &str,
    headers: &HeaderMap,
    slot: Arc<Connection>,
    pending: Weak<()>,
) -> Result<Reply, Failure> {
    let (file, meta) = source.open().ok_or(MISSING)?;
    let wav = quality(headers, WAV);
    let original = source.original().filter(|mime| {
        let q = quality(headers, mime);
        q > 0.0 && q >= wav
    });
    let (mut file, len, mime, tag) = if let Some(mime) = original {
        // The track ID already covers path, size, mtime and span. Include
        // replacement and metadata changes even when mtime was restored.
        let identity = format!(
            "{id}:{}:{}:{}:{}",
            meta.dev(),
            meta.ino(),
            meta.ctime(),
            meta.ctime_nsec()
        );
        (file, meta.len(), mime, blake3::hash(identity.as_bytes()))
    } else if wav > 0.0 {
        let (file, len, hash) = convert(source, file, pending)?;
        (file, len, WAV, hash)
    } else {
        return Err(UNACCEPTABLE);
    };
    let tag = format!("\"{tag}\"");
    let mut reply = match interval(headers, &tag, len) {
        Err(()) => {
            let mut reply = json_response(416, json!({"error":{"code":"bad_range"}}));
            reply
                .headers_mut()
                .insert("Content-Range", format!("bytes */{len}").parse().unwrap());
            reply
        }
        Ok(range) => {
            let mut reply = response(200, mime, Vec::new());
            let count = if let Some((start, end)) = range {
                *reply.status_mut() = hyper::StatusCode::PARTIAL_CONTENT;
                reply.headers_mut().insert(
                    "Content-Range",
                    format!("bytes {start}-{end}/{len}").parse().unwrap(),
                );
                file.seek(SeekFrom::Start(start)).map_err(|_| UNAVAILABLE)?;
                end - start + 1
            } else {
                len
            };
            reply.headers_mut().insert("Content-Length", count.into());
            *reply.body_mut() = Either::Right(transfer(file, count, slot));
            reply
        }
    };
    reply.headers_mut().insert("ETag", tag.parse().unwrap());
    reply
        .headers_mut()
        .insert("Accept-Ranges", "bytes".parse().unwrap());
    reply
        .headers_mut()
        .insert("Vary", "Accept".parse().unwrap());
    Ok(reply)
}

// Codec duration estimates can include encoder delay or omit a final packet.
// Spool only the negotiated PCM representation to a private, unlinked file so
// byte ranges and validators describe the exact samples, even on retries.
fn convert(
    source: &Source,
    file: File,
    pending: Weak<()>,
) -> Result<(File, u64, blake3::Hash), Failure> {
    let media = Media::from_file(file, source.size as u64);
    let mut decoder = crate::audio::decode::open(media, &source.rel).map_err(|_| UNACCEPTABLE)?;
    let spec = decoder.spec();
    let channels = spec.channels;
    let rate = spec.sample_rate;
    if !(1..=2).contains(&channels) || !(1..=768000).contains(&rate) {
        return Err(UNACCEPTABLE);
    }
    let mut output = tempfile::tempfile().map_err(|_| UNAVAILABLE)?;
    output.seek(SeekFrom::Start(44)).map_err(|_| UNAVAILABLE)?;
    let mut hash = blake3::Hasher::new();
    let mut length = 0u32;
    let mut samples = vec![0.0; 16384];
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    // Decode forward to the exact CUE boundary. A codec seek may land
    // earlier, and emitting even one packet of the preceding track is wrong.
    let start = source.span.map_or(0, |s| s.start_frame as u64);
    let end = source
        .span
        .and_then(|s| s.end_frame)
        .map_or(u64::MAX, |n| n as u64);
    if start >= end {
        return Err(UNACCEPTABLE);
    }
    while decoder.position() < end {
        if pending.strong_count() == 0 {
            return Err(UNAVAILABLE);
        }
        let pos = decoder.position();
        let count = decoder.read(&mut samples).map_err(|_| UNACCEPTABLE)? as u64;
        if count == 0 {
            break;
        }
        let first = start.saturating_sub(pos).min(count);
        let last = (end - pos).min(count);
        bytes.clear();
        for sample in
            &samples[(first * channels as u64) as usize..(last * channels as u64) as usize]
        {
            let pcm = (sample * 32768.0).round() as i16;
            bytes.extend_from_slice(&pcm.to_le_bytes());
        }
        length += bytes.len() as u32;
        if length > 512 * 1024 * 1024 {
            return Err(UNACCEPTABLE);
        }
        hash.update(&bytes);
        output.write_all(&bytes).map_err(|_| UNAVAILABLE)?;
    }
    if length == 0 {
        return Err(UNACCEPTABLE);
    }
    let align = channels * 2;
    let mut header = Vec::with_capacity(44);
    header.extend(b"RIFF");
    header.extend((36 + length).to_le_bytes());
    header.extend(b"WAVEfmt \x10\0\0\0\x01\0");
    header.extend(channels.to_le_bytes());
    header.extend(rate.to_le_bytes());
    header.extend((rate * align as u32).to_le_bytes());
    header.extend(align.to_le_bytes());
    header.extend(b"\x10\0data");
    header.extend(length.to_le_bytes());
    hash.update(&header);
    output
        .rewind()
        .and_then(|_| output.write_all(&header))
        .and_then(|_| output.rewind())
        .map_err(|_| UNAVAILABLE)?;
    Ok((output, u64::from(length) + 44, hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_requires_one_satisfiable_byte_interval() {
        let mut h = HeaderMap::new();
        let tag = "\"original\"";
        assert_eq!(interval(&h, tag, 10), Ok(None));
        for (spec, expected) in [
            ("bytes=0-0", (0, 0)),
            ("bytes=7-22", (7, 9)),
            ("bytes=9-", (9, 9)),
            ("bytes=-20", (0, 9)),
            ("bytes=-3", (7, 9)),
        ] {
            h.insert(RANGE, spec.parse().unwrap());
            assert_eq!(interval(&h, tag, 10), Ok(Some(expected)));
            assert_eq!(interval(&h, tag, 0), Err(()));
        }
        for spec in [
            "bytes=0-1,3-4",
            "bytes=-0",
            "bytes=10-",
            "bytes=2-1",
            "bytes=-",
            "bytes=+1-3",
            "bytes=2--",
            "bytes=1- 2",
            "bits=1-2",
            "bytes=18446744073709551616-",
        ] {
            h.insert(RANGE, spec.parse().unwrap());
            assert_eq!(interval(&h, tag, 10), Err(()), "{spec}");
        }
        h.insert(RANGE, "bytes=0-2".parse().unwrap());
        h.insert(IF_RANGE, tag.parse().unwrap());
        assert_eq!(interval(&h, tag, 10), Ok(Some((0, 2))));
        h.append(RANGE, "bytes=3-4".parse().unwrap());
        assert_eq!(interval(&h, tag, 10), Err(()));
        h.insert(IF_RANGE, "W/\"original\"".parse().unwrap());
        assert_eq!(interval(&h, tag, 10), Ok(None));
    }

    #[test]
    fn explicit_format_overrides_wildcards() {
        let mut h = HeaderMap::new();
        assert_eq!(quality(&h, WAV), 1.0);
        h.append(ACCEPT, "*/*, audio/*;q=0.3".parse().unwrap());
        h.append(ACCEPT, "audio/flac;q=0, AUDIO/WAV;q=0.9".parse().unwrap());
        assert_eq!(quality(&h, WAV), 0.9);
        assert_eq!(quality(&h, "audio/flac"), 0.0);
        assert_eq!(quality(&h, "audio/aac"), 0.3);
    }
}
