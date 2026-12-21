//! Raw HTTP text: rendering flows for the UI and parsing Repeater input.

use std::{borrow::Cow, io::Read};

use anyhow::{anyhow, bail, Result};
use bytes::Bytes;
use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};

use crate::store::Flow;

/// Bodies larger than this are truncated in the viewer; the full body is still
/// stored and can be fetched with the full-text renderers below ("Show all").
/// Kept modest so opening a request stays instant even for big responses.
pub const VIEW_LIMIT: usize = 256 * 1024;

pub fn request_text(f: &Flow) -> String {
    request_text_impl(f, false)
}

/// Full request, no view cap (for the viewer's Show all).
pub fn request_text_full(f: &Flow) -> String {
    request_text_impl(f, true)
}

fn request_text_impl(f: &Flow, full: bool) -> String {
    let start = format!("{} {} {}", f.summary.method, f.summary.path, f.version);
    let mut out = render(&start, &f.req_headers, &f.req_body, full);
    if f.req_truncated {
        out.push_str(&truncation_note(f.req_body.len(), None));
    }
    out
}

/// Bytes shown as a hex dump for a binary body in the Pretty (hex) view.
const HEX_VIEW_LIMIT: usize = 64 * 1024;

/// Whether a body looks binary rather than text. A NUL byte in the sample is a strong
/// signal, but many binary formats (PDF, some images/fonts) start with ASCII and only
/// hit a NUL well past the first KB, so the Content-Type is the primary signal:
/// anything that is not a text-ish media type is binary. Missing/unknown Content-Type
/// falls back to the NUL sniff. Used only to OFFER a hex (Pretty) view; the Raw view
/// always shows the body as-is.
fn is_binary_body(headers: &[(String, String)], decoded: &[u8]) -> bool {
    if decoded[..decoded.len().min(4096)].contains(&0) {
        return true;
    }
    match header(headers, "content-type").map(|v| v.split(';').next().unwrap_or("").trim().to_ascii_lowercase()) {
        Some(ct) if !ct.is_empty() => {
            let texty = ct.starts_with("text/")
                || ct.starts_with("multipart/")
                || ct.contains("json")
                || ct.contains("xml")
                || ct.contains("javascript")
                || ct.contains("ecmascript")
                || ct.contains("csv")
                || ct == "application/x-www-form-urlencoded"
                || ct == "application/graphql";
            !texty
        }
        // No Content-Type: the NUL sniff already said it looks like text.
        _ => false,
    }
}

/// Whether a body looks binary (so the UI can offer a hex Pretty view). Cheap: only a
/// small prefix is decoded for the sniff.
pub fn body_is_binary(headers: &[(String, String)], body: &[u8]) -> bool {
    if body.is_empty() {
        return false;
    }
    let (decoded, _) = decode_body_capped(headers, body, 8192);
    is_binary_body(headers, &decoded)
}

/// A hex dump of the body (Content-Encoding undone), capped, for the Pretty view.
pub fn hex_view(headers: &[(String, String)], body: &[u8]) -> String {
    if body.is_empty() {
        return String::new();
    }
    let (decoded, _more) = decode_body_capped(headers, body, VIEW_LIMIT);
    hex_dump(&decoded, HEX_VIEW_LIMIT)
}

/// True when the viewer would cut this body, so a "Show all" is offered. Uses a
/// capped decode so a huge/compressed body isn't fully expanded just to decide.
pub fn view_truncated(headers: &[(String, String)], body: &[u8]) -> bool {
    if body.is_empty() {
        return false;
    }
    let (decoded, more) = decode_body_capped(headers, body, VIEW_LIMIT);
    decoded.len() > VIEW_LIMIT || more
}

pub fn response_text(f: &Flow) -> String {
    response_text_impl(f, false)
}

/// Full response, no view cap (for the viewer's Show all).
pub fn response_text_full(f: &Flow) -> String {
    response_text_impl(f, true)
}

/// Full message text for machine processing by an extension: headers plus the body
/// with Content-Encoding undone, as lossy UTF-8, and WITHOUT the viewer's hex-dump /
/// placeholder / truncation rendering. An extension needs the real payload (e.g. a
/// base64 or encrypted body), not a human hex view.
pub fn request_text_for_processing(f: &Flow) -> String {
    let start = format!("{} {} {}", f.summary.method, f.summary.path, f.version);
    proc_message(&start, &f.req_headers, &f.req_body)
}

pub fn response_text_for_processing(f: &Flow) -> String {
    if f.res_version.is_empty() {
        return String::new();
    }
    let start = format!("{} {} {}", f.res_version, f.summary.status, f.res_reason);
    proc_message(start.trim_end(), &f.res_headers, &f.res_body)
}

fn proc_message(start_line: &str, headers: &[(String, String)], body: &[u8]) -> String {
    let decoded = decode_body(headers, body);
    let mut out = message_head(start_line, headers);
    out.reserve(decoded.len());
    out.push_str(&String::from_utf8_lossy(&decoded));
    out
}

fn response_text_impl(f: &Flow, full: bool) -> String {
    // No status line means no response is on file, and that is three different
    // situations, not one. Telling them apart is the whole point: only one of them is
    // a failure, and only one of them names the target as the party at fault.
    if f.res_version.is_empty() {
        // Still out there. Nothing has gone wrong, so nothing is reported as wrong.
        if f.summary.pending {
            return concat!(
                "-- waiting for the response --\n",
                "The request is out at the target and no answer has arrived yet. Nothing has\n",
                "failed, and Ngintip sets no deadline of its own: it waits for as long as the\n",
                "client holding this exchange open is willing to wait.\n",
                "\n",
                "This pane fills in by itself the moment a response is recorded.",
            )
            .to_string();
        }
        // The client gave up while Ngintip still had the request, so the target was
        // never asked. Said first because it is the stronger fact: there is no exchange
        // with the target to reason about at all, and reading this row as evidence that
        // the target was reached would be reading it exactly backwards.
        if f.summary.unsent {
            return concat!(
                "-- the request never left Ngintip --\n",
                "The client gave up before this request was handed to the target, so the target\n",
                "never saw it and never had anything to answer.\n",
                "\n",
                "That window is Ngintip's own work on the request: an extension's process_request\n",
                "hook, which runs as a separate process. A client whose timeout is shorter than\n",
                "that hook takes hangs up inside it.\n",
                "\n",
                "The request is kept because it is what the client asked for, which is evidence\n",
                "in its own right. It is not evidence about the target.",
            )
            .to_string();
        }
        // No answer, and nothing is waiting for one any more. Said of the record, not
        // of the target. Deliberately not "nothing came back": that reads as a target
        // that went silent, and the usual cause is the opposite. The target answers
        // fine and there is no longer anything holding the question.
        let no_answer = concat!(
            "-- no response recorded --\n",
            "No answer was ever filed for this request. That is a fact about this record and\n",
            "not about the target, which may have answered perfectly well.\n",
            "\n",
            "The exchange waiting for that answer belongs to the client's connection. When the\n",
            "client reaches its own timeout and hangs up, the exchange is torn down, and the\n",
            "part of it that was waiting upstream goes with it: the answer arrives with nothing\n",
            "left holding the question. The request itself was not withdrawn from the target.\n",
            "\n",
            "A target that really failed is recorded with its own failure message instead of\n",
            "this one, so do not write this up as a timeout or a broken endpoint.",
        );
        let Some(err) = f.summary.error.as_deref() else {
            // An empty error is now how an unanswered request is stored, so this is the
            // ordinary case: a row reopened from a project file, or one whose client
            // left while this session was running.
            return no_answer.to_string();
        };
        // Builds before the `pending` flag existed put a sentence in `error` for the
        // same state, including an older wording of it. Those rows sit in live project
        // files and a text column has no migration, so they are still read as this.
        if err.ends_with(crate::proxy::NO_RESPONSE) {
            return no_answer.to_string();
        }
        return format!("-- upstream error --\n{err}");
    }
    let start = format!("{} {} {}", f.res_version, f.summary.status, f.res_reason);
    let mut out = render(start.trim_end(), &f.res_headers, &f.res_body, full);
    if f.res_truncated {
        out.push_str(&truncation_note(f.res_body.len(), Some(f.summary.length)));
    }
    if f.summary.streaming {
        out.push_str(&format!("\n\n[{}: response still streaming...]", crate::brand::NAME));
    } else if let Some(err) = &f.summary.error {
        out.push_str(&format!("\n\n[{}: {err}]", crate::brand::NAME));
    }
    out
}

fn truncation_note(stored: usize, total: Option<usize>) -> String {
    let app = crate::brand::NAME;
    match total {
        Some(total) => format!("\n\n[{app}: body is {total} bytes; only the first {stored} are shown]"),
        None => format!("\n\n[{app}: body larger than the view limit; only the first {stored} bytes are shown]"),
    }
}

pub fn message_text(start_line: &str, headers: &[(String, String)], body: &[u8]) -> String {
    render(start_line, headers, body, false)
}

/// Write the header lines, folding several request `Cookie` fields into a single
/// `Cookie:` line (joined by "; ") the way the request is actually sent upstream.
/// An HTTP/2 client splits its cookie jar across many `cookie` fields, which the
/// viewer/editor would otherwise show as an ugly stack. Response `Set-Cookie`
/// headers are left untouched: several of those are normal and each must stay on
/// its own line. Folding is lossless: every cookie is still shown.
fn write_headers(out: &mut String, headers: &[(String, String)]) {
    let mut cookie_done = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("cookie") {
            if cookie_done {
                continue; // already emitted the joined line at the first cookie
            }
            cookie_done = true;
            let joined = headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("cookie"))
                .map(|(_, v)| v.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("; ");
            out.push_str(k);
            out.push_str(": ");
            out.push_str(&joined);
            out.push('\n');
            continue;
        }
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        out.push('\n');
    }
}

fn render(start_line: &str, headers: &[(String, String)], body: &[u8], full: bool) -> String {
    let mut out = message_head(start_line, headers);
    out.reserve(body.len().min(if full { body.len() } else { VIEW_LIMIT }));
    out.push_str(&body_text_impl(headers, body, full));
    out
}

/// Start line, header lines, and the blank line that ends them: a message with no body.
///
/// This is the one definition of a message head, so a headers-only read cannot disagree
/// with the same message read whole. That matters because `write_headers` folds several
/// `Cookie` fields into a single line, which is exactly the header an authorization test
/// is reading.
pub fn message_head(start_line: &str, headers: &[(String, String)]) -> String {
    let mut out = String::with_capacity(256);
    out.push_str(start_line);
    out.push('\n');
    write_headers(&mut out, headers);
    out.push('\n');
    out
}

pub fn request_head(f: &Flow) -> String {
    message_head(&format!("{} {} {}", f.summary.method, f.summary.path, f.version), &f.req_headers)
}

/// Response head, or `None` when the request never got a response.
pub fn response_head(f: &Flow) -> Option<String> {
    if f.res_version.is_empty() {
        return None;
    }
    let start = format!("{} {} {}", f.res_version, f.summary.status, f.res_reason);
    Some(message_head(start.trim_end(), &f.res_headers))
}

/// Part of a decoded body, as text, for a caller that wants a page of a large body
/// rather than all of it.
pub struct BodySlice {
    /// The slice, as lossy UTF-8 of the decoded bytes.
    pub text: String,
    /// Byte offset this slice starts at.
    pub start: usize,
    /// Byte offset the next slice should start at (the end of this one).
    pub next: usize,
    /// Whether any decoded bytes follow this slice.
    pub more: bool,
}

/// A byte range of the body with Content-Encoding undone.
///
/// `offset` and `max` count BYTES of the decoded body, because every other size in this
/// API (`Content-Length`, a summary's `length`) is in bytes; counting characters would
/// make the caller's arithmetic disagree with those numbers. The end is snapped down to
/// a UTF-8 boundary so no character is split across two pages, and `next` reports where
/// that landed, so a caller that pages by `next` never sees a split character at all.
///
/// Only as much as the range needs is decompressed, so a body that expands to hundreds
/// of megabytes is never fully expanded to serve its first page.
pub fn body_slice(headers: &[(String, String)], body: &[u8], offset: usize, max: usize) -> BodySlice {
    let want = offset.saturating_add(max);
    let (decoded, beyond) = decode_body_capped(headers, body, want);
    if offset >= decoded.len() {
        // Past the end: honest emptiness, not an error. `beyond` can still be true when
        // the caller asked for an offset inside a body we only decoded part of.
        return BodySlice { text: String::new(), start: decoded.len(), next: decoded.len(), more: beyond };
    }
    let mut end = decoded.len().min(want);
    // Snap the end off the middle of a character. We are already at a boundary when we
    // stopped at the end of what was decoded, or when the next byte begins a new
    // character (a UTF-8 continuation byte is 0b10xxxxxx, a lead byte never is).
    if end < decoded.len() && decoded[end] & 0xC0 == 0x80 {
        let mut e = end;
        while e > offset && decoded[e] & 0xC0 == 0x80 {
            e -= 1;
        }
        // Keep the unsnapped end when snapping would return nothing: a replacement
        // character beats a caller that can never make progress. That only happens when
        // `max` is smaller than the single character sitting at `offset`.
        if e > offset {
            end = e;
        }
    }
    BodySlice {
        text: String::from_utf8_lossy(&decoded[offset..end]).into_owned(),
        start: offset,
        next: end,
        more: beyond || end < decoded.len(),
    }
}

/// A byte range of the decoded body, as bytes.
///
/// Same bounds as [`body_slice`], but nothing is turned into text, so a body that is not
/// UTF-8 survives it. Returns the range and whether more follows.
pub fn body_range(headers: &[(String, String)], body: &[u8], offset: usize, max: usize) -> (Vec<u8>, bool) {
    let want = offset.saturating_add(max);
    let (decoded, beyond) = decode_body_capped(headers, body, want);
    if offset >= decoded.len() {
        return (Vec::new(), beyond);
    }
    let end = decoded.len().min(want);
    (decoded[offset..end].to_vec(), beyond || end < decoded.len())
}

/// Decoded body length when it can be known without decompressing: an unencoded body is
/// its own stored length. Under gzip/br/zstd the true length is unknowable short of a
/// full decode, so this returns `None` rather than guessing.
pub fn decoded_len(headers: &[(String, String)], body: &[u8]) -> Option<usize> {
    match header(headers, "content-encoding").map(|v| v.trim().to_ascii_lowercase()) {
        None => Some(body.len()),
        Some(e) if e.is_empty() || e == "identity" => Some(body.len()),
        Some(_) => None,
    }
}

/// Body with Content-Encoding (gzip/deflate/br) undone when possible.
pub fn decode_body<'a>(headers: &[(String, String)], body: &'a [u8]) -> Cow<'a, [u8]> {
    let encoding = header(headers, "content-encoding").map(|v| v.trim().to_ascii_lowercase());

    match encoding.as_deref() {
        Some("gzip" | "x-gzip") => read_all(GzDecoder::new(body))
            .map(Cow::Owned)
            .unwrap_or(Cow::Borrowed(body)),
        Some("deflate") => read_all(ZlibDecoder::new(body))
            .or_else(|_| read_all(DeflateDecoder::new(body)))
            .map(Cow::Owned)
            .unwrap_or(Cow::Borrowed(body)),
        Some("br") => read_all(brotli_decompressor::Decompressor::new(body, 4096))
            .map(Cow::Owned)
            .unwrap_or(Cow::Borrowed(body)),
        Some("zstd") => ruzstd::StreamingDecoder::new(body)
            .ok()
            .and_then(|dec| read_all(dec).ok())
            .map(Cow::Owned)
            .unwrap_or(Cow::Borrowed(body)),
        _ => Cow::Borrowed(body),
    }
}

/// Read at most `cap`+1 bytes from a reader, stopping early. Bounds the work when
/// only a capped view is needed, so a body that decompresses to hundreds of MB
/// (or a decompression bomb) doesn't get fully expanded just to show 512 KB.
fn read_capped(mut r: impl Read, cap: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(cap.min(1 << 16) + 1);
    let mut chunk = [0u8; 8192];
    loop {
        match r.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                out.extend_from_slice(&chunk[..n]);
                if out.len() > cap {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    out
}

/// Like [`decode_body`] but decodes at most `cap`+1 bytes. Returns the (possibly
/// partial) decoded bytes and whether there is more beyond the cap.
pub fn decode_body_capped(headers: &[(String, String)], body: &[u8], cap: usize) -> (Vec<u8>, bool) {
    let encoding = header(headers, "content-encoding").map(|v| v.trim().to_ascii_lowercase());
    let decoded: Option<Vec<u8>> = match encoding.as_deref() {
        Some("gzip" | "x-gzip") => Some(read_capped(GzDecoder::new(body), cap)),
        Some("deflate") => {
            let z = read_capped(ZlibDecoder::new(body), cap);
            if z.is_empty() && !body.is_empty() {
                Some(read_capped(DeflateDecoder::new(body), cap))
            } else {
                Some(z)
            }
        }
        Some("br") => Some(read_capped(brotli_decompressor::Decompressor::new(body, 4096), cap)),
        Some("zstd") => ruzstd::StreamingDecoder::new(body).ok().map(|dec| read_capped(dec, cap)),
        _ => None,
    };
    // Fall back to the raw (compressed) bytes when there's no encoding or decoding
    // produced nothing, mirroring decode_body's best-effort behaviour.
    let out = match decoded {
        Some(d) if !d.is_empty() || body.is_empty() => d,
        // `saturating_add`, not `+`: `cap` is `offset + max` from a caller paging a body,
        // and `history_get` would hand an MCP client's `offset` straight through. At
        // `usize::MAX` the add overflowed and took the whole process down with it in a
        // debug build, and wrapped to 0 in a release one, which silently turned "the rest
        // of this body" into "nothing". The caller's bound is checked too, but this is
        // the line that cannot be reached with a bad `cap` no matter who calls it.
        _ => body[..body.len().min(cap.saturating_add(1))].to_vec(),
    };
    let more = out.len() > cap;
    (out, more)
}

/// Human-readable body: decompressed when possible, a hex dump for binary.
/// This is what the editors show, so an edit is compared against it.
pub fn body_text(headers: &[(String, String)], body: &[u8]) -> String {
    body_text_impl(headers, body, false)
}

fn body_text_impl(headers: &[(String, String)], body: &[u8], full: bool) -> String {
    if body.is_empty() {
        return String::new();
    }
    // Full "Show all": decode everything. Default view: decode at most VIEW_LIMIT
    // so a body that expands to hundreds of MB does not freeze the app.
    // The Raw view always shows the body as-is (Content-Encoding undone), never a hex
    // dump. Hex is a separate Pretty view (see hex_view), fetched on demand.
    if full {
        let decoded = decode_body(headers, body);
        return String::from_utf8_lossy(&decoded).into_owned();
    }

    let (decoded, more) = decode_body_capped(headers, body, VIEW_LIMIT);
    let text = String::from_utf8_lossy(&decoded);
    if !more && text.len() <= VIEW_LIMIT {
        return text.into_owned();
    }
    let mut cut = text.len().min(VIEW_LIMIT);
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n\n[truncated: showing the first {} bytes; use Show all for the rest]", &text[..cut], cut)
}

/// Classic `offset  hex  |ascii|` dump, capped at `limit` bytes with a note.
fn hex_dump(data: &[u8], limit: usize) -> String {
    let shown = &data[..data.len().min(limit)];
    // 16 bytes per row -> ~78 chars; preallocate roughly.
    let mut out = String::with_capacity(shown.len() / 16 * 80 + 64);
    for (row, chunk) in shown.chunks(16).enumerate() {
        out.push_str(&format!("{:08x}  ", row * 16));
        for (i, b) in chunk.iter().enumerate() {
            out.push_str(&format!("{b:02x} "));
            if i == 7 {
                out.push(' ');
            }
        }
        for i in chunk.len()..16 {
            out.push_str("   ");
            if i == 7 {
                out.push(' ');
            }
        }
        out.push_str(" |");
        for b in chunk {
            out.push(if b.is_ascii_graphic() || *b == b' ' { *b as char } else { '.' });
        }
        out.push_str("|\n");
    }
    if data.len() > shown.len() {
        out.push_str(&format!("\n[binary body: hex dump of the first {} of {} bytes]", shown.len(), data.len()));
    } else {
        out.push_str(&format!("\n[binary body: {} bytes]", data.len()));
    }
    out
}

/// Whatever decodes before an error still counts (e.g. a body truncated for storage).
fn read_all(mut r: impl Read) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    match r.read_to_end(&mut out) {
        Err(e) if out.is_empty() => Err(e),
        _ => Ok(out),
    }
}

/// Largest image the viewer will preview inline.
const MAX_PREVIEW: usize = 8 * 1024 * 1024;

/// Whether the response looks like an image (cheap header check), so the UI can
/// offer a Preview tab without eagerly base64-encoding the whole image.
pub fn is_image(headers: &[(String, String)], body: &[u8]) -> bool {
    !body.is_empty()
        && header(headers, "content-type")
            .map(|v| v.split(';').next().unwrap_or("").trim().to_ascii_lowercase().starts_with("image/"))
            .unwrap_or(false)
}

/// `data:` URL for image bodies so the UI can render a preview.
pub fn image_data_url(headers: &[(String, String)], body: &[u8]) -> Option<String> {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mime = header(headers, "content-type")
        .map(|v| v.split(';').next().unwrap_or("").trim().to_ascii_lowercase())?;
    if !mime.starts_with("image/") || body.is_empty() {
        return None;
    }
    let decoded = decode_body(headers, body);
    if decoded.len() > MAX_PREVIEW {
        return None;
    }
    Some(format!("data:{mime};base64,{}", STANDARD.encode(&decoded)))
}

pub struct RawRequest {
    pub method: String,
    pub target: String,
    /// As written on the request line, e.g. `HTTP/1.1` or `HTTP/2` (default `HTTP/1.1`).
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

pub struct RawResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

/// Lenient parser for hand-edited requests (accepts `\n` or `\r\n`).
pub fn parse_request(raw: &str) -> Result<RawRequest> {
    let (start, headers, body) = parse_message(raw, "request")?;
    let mut parts = start.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        bail!("invalid request line: {start:?}");
    };
    Ok(RawRequest {
        method: method.to_string(),
        target: target.to_string(),
        version: parts.next().unwrap_or("HTTP/1.1").to_ascii_uppercase(),
        headers,
        body,
    })
}

/// Lenient parser for an edited response: `HTTP/1.1 200 OK`, headers, body.
pub fn parse_response(raw: &str) -> Result<RawResponse> {
    let (start, headers, body) = parse_message(raw, "response")?;
    let status = start
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|s| (100..1000).contains(s))
        .ok_or_else(|| anyhow!("invalid status line: {start:?}"))?;
    Ok(RawResponse { status, headers, body })
}

fn parse_message(raw: &str, what: &str) -> Result<(String, Vec<(String, String)>, Bytes)> {
    let norm = raw.replace("\r\n", "\n");
    let norm = norm.trim_start_matches('\n');
    let (head, body) = match norm.find("\n\n") {
        Some(i) => (&norm[..i], &norm[i + 2..]),
        None => (norm.trim_end_matches('\n'), ""),
    };

    let mut lines = head.lines();
    let start = lines.next().ok_or_else(|| anyhow!("{what} is empty"))?;

    let mut headers = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let (k, v) = line
            .split_once(':')
            .ok_or_else(|| anyhow!("invalid header: {line:?}"))?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    Ok((start.to_string(), headers, Bytes::copy_from_slice(body.as_bytes())))
}

/// Editors only produce `\n`. Use `\r\n` again when the original body did
/// (or, without an original, for multipart bodies, which require it).
pub fn restore_crlf(body: &[u8], original: Option<&[u8]>, headers: &[(String, String)]) -> Bytes {
    let wants_crlf = match original {
        Some(orig) => {
            let crlf = orig.windows(2).filter(|w| w == b"\r\n").count();
            crlf > 0 && crlf == orig.iter().filter(|&&b| b == b'\n').count()
        }
        None => header(headers, "content-type").is_some_and(|ct| ct.to_ascii_lowercase().starts_with("multipart/")),
    };
    if !wants_crlf || !body.contains(&b'\n') {
        return Bytes::copy_from_slice(body);
    }
    let text = String::from_utf8_lossy(body).replace("\r\n", "\n").replace('\n', "\r\n");
    Bytes::from(text)
}

/// False when the body isn't actually in its declared Content-Encoding
/// (e.g. an edited, now-plain body under a stale `gzip` header).
pub fn matches_encoding(headers: &[(String, String)], body: &[u8]) -> bool {
    let Some(enc) = header(headers, "content-encoding").map(|v| v.trim().to_ascii_lowercase()) else {
        return true;
    };
    if body.is_empty() {
        return true;
    }
    let complete = |mut r: Box<dyn Read + '_>| {
        let mut out = Vec::new();
        r.read_to_end(&mut out).is_ok()
    };
    match enc.as_str() {
        "gzip" | "x-gzip" => complete(Box::new(GzDecoder::new(body))),
        "deflate" => complete(Box::new(ZlibDecoder::new(body))) || complete(Box::new(DeflateDecoder::new(body))),
        "br" => complete(Box::new(brotli_decompressor::Decompressor::new(body, 4096))),
        // Unknown codings: leave the header alone.
        _ => true,
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row with no response must not be presented as a target that failed. One of
    /// these is Ngintip saying it has no answer on record; the other is the target
    /// refusing to give one, and they get different headings.
    #[test]
    fn a_missing_response_is_only_called_an_upstream_error_when_it_was_one() {
        let mut waiting = Flow::request(1, &http::Method::GET, &"http://h/p".parse().unwrap(), http::Version::HTTP_11, &http::HeaderMap::new(), bytes::Bytes::new());
        waiting.set_error(crate::proxy::NO_RESPONSE.to_string());
        let shown = response_text(&waiting);
        assert!(shown.starts_with("-- no response recorded --"), "{shown}");
        assert!(!shown.contains("upstream error"), "{shown}");

        // A row written by the earlier wording of the same state reads the same way.
        let mut older = waiting.clone();
        older.set_error("sent upstream, no response recorded".to_string());
        assert!(response_text(&older).starts_with("-- no response recorded --"));

        let mut failed = waiting.clone();
        failed.set_error("connection error: Operation timed out (os error 60)".to_string());
        let shown = response_text(&failed);
        assert!(shown.starts_with("-- upstream error --"), "{shown}");
        assert!(shown.contains("os error 60"), "{shown}");
    }

    #[test]
    fn restores_crlf_like_the_original() {
        let none: Vec<(String, String)> = vec![];
        assert_eq!(&restore_crlf(b"a\nb", Some(b"x\r\ny"), &none)[..], b"a\r\nb");
        assert_eq!(&restore_crlf(b"a\nb", Some(b"x\ny"), &none)[..], b"a\nb");
        assert_eq!(&restore_crlf(b"a\nb", None, &none)[..], b"a\nb");
        let multipart = vec![("Content-Type".to_string(), "multipart/form-data; boundary=x".to_string())];
        assert_eq!(&restore_crlf(b"--x\nA\n--x--", None, &multipart)[..], b"--x\r\nA\r\n--x--");
    }

    #[test]
    fn folds_request_cookies_but_keeps_set_cookie_separate() {
        // Several request Cookie fields (as an HTTP/2 client / a pre-fix capture
        // stores them) collapse into one tidy line, at the first cookie's position.
        let req_headers = vec![
            ("Host".to_string(), "x".to_string()),
            ("Cookie".to_string(), "a=1".to_string()),
            ("Cookie".to_string(), "b=2".to_string()),
            ("Cookie".to_string(), "c=3".to_string()),
            ("Accept".to_string(), "*/*".to_string()),
        ];
        let text = message_text("GET / HTTP/2", &req_headers, b"");
        let cookie_lines: Vec<&str> = text.lines().filter(|l| l.to_ascii_lowercase().starts_with("cookie:")).collect();
        assert_eq!(cookie_lines, vec!["Cookie: a=1; b=2; c=3"], "cookies fold into one line: {text}");
        assert!(text.find("Cookie:").unwrap() < text.find("Accept:").unwrap(), "cookie keeps its position: {text}");

        // Response Set-Cookie headers are NOT folded: several are normal and each
        // must stay on its own line.
        let res_headers = vec![
            ("Set-Cookie".to_string(), "a=1; Path=/".to_string()),
            ("Set-Cookie".to_string(), "b=2; HttpOnly".to_string()),
        ];
        let text = message_text("HTTP/1.1 200 OK", &res_headers, b"");
        let n = text.lines().filter(|l| l.to_ascii_lowercase().starts_with("set-cookie:")).count();
        assert_eq!(n, 2, "multiple Set-Cookie stay separate: {text}");
    }

    #[test]
    fn parses_edited_response() {
        let r = parse_response("HTTP/1.1 403 Forbidden\nX-A: 1\n\nnope").unwrap();
        assert_eq!((r.status, r.headers[0].1.as_str(), &r.body[..]), (403, "1", &b"nope"[..]));
        assert!(parse_response("HTTP/1.1 abc\n\n").is_err());
    }

    #[test]
    fn large_compressed_body_is_capped_in_the_view() {
        use std::io::Write;
        // 4 MB that expands well past VIEW_LIMIT but gzips to a few KB.
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&vec![b'a'; 4 * 1024 * 1024]).unwrap();
        let gz = enc.finish().unwrap();
        let headers = vec![("content-encoding".to_string(), "gzip".to_string())];
        // The view is capped near VIEW_LIMIT (not the full 4 MB) and flagged truncated.
        assert!(view_truncated(&headers, &gz));
        let view = body_text(&headers, &gz);
        assert!(view.contains("[truncated"), "expected a truncation note");
        assert!(view.len() < VIEW_LIMIT + 512, "view should be about VIEW_LIMIT, got {}", view.len());
        // The capped decode only reads a bit past the cap, not the whole 4 MB.
        let (decoded, more) = decode_body_capped(&headers, &gz, VIEW_LIMIT);
        assert!(more && decoded.len() <= VIEW_LIMIT + 8192);
    }

    #[test]
    fn body_slice_pages_without_splitting_a_character() {
        let none: Vec<(String, String)> = vec![];
        // Pages reassemble into exactly the original bytes, and no page ever ends in the
        // middle of a character.
        let src = "ab\u{20ac}cd h\u{e9}llo \u{1f600} tail".as_bytes().to_vec();
        for max in [1usize, 2, 3, 4, 5, 7, 16, 1024] {
            let mut out = String::new();
            let mut at = 0usize;
            let mut guard = 0;
            loop {
                let s = body_slice(&none, &src, at, max);
                guard += 1;
                assert!(guard < 200, "body_slice must make progress (max={max})");
                out.push_str(&s.text);
                assert!(s.next > at || !s.more, "no progress at {at} (max={max})");
                at = s.next;
                if !s.more {
                    break;
                }
            }
            if max >= 4 {
                // Every character fits in a page, so nothing is ever cut.
                assert_eq!(out.as_bytes(), &src[..], "reassembled at max={max}");
                assert!(!out.contains('\u{fffd}'), "no replacement char at max={max}");
            } else {
                // A page too small for a character has to cut one; it must still finish.
                assert!(out.len() >= src.len() / 2, "still produced the body at max={max}");
            }
        }

        // Past the end is empty, not an error, and reports nothing more.
        let past = body_slice(&none, &src, 10_000, 16);
        assert!(past.text.is_empty() && !past.more);

        // The offset is honoured and `next` points just past what came back.
        let mid = body_slice(&none, b"0123456789", 3, 4);
        assert_eq!((mid.text.as_str(), mid.start, mid.next, mid.more), ("3456", 3, 7, true));
        let tail = body_slice(&none, b"0123456789", 7, 4);
        assert_eq!((tail.text.as_str(), tail.next, tail.more), ("789", 10, false));
    }

    #[test]
    fn decoded_len_is_known_only_without_an_encoding() {
        let none: Vec<(String, String)> = vec![];
        assert_eq!(decoded_len(&none, b"hello"), Some(5));
        let id = vec![("content-encoding".to_string(), "identity".to_string())];
        assert_eq!(decoded_len(&id, b"hello"), Some(5));
        let gz = vec![("content-encoding".to_string(), "gzip".to_string())];
        assert_eq!(decoded_len(&gz, b"\x1f\x8b..."), None, "a compressed length is not knowable here");
    }

    #[test]
    fn a_head_matches_the_same_message_read_whole() {
        // The folded Cookie line is the case that would drift if the head were rebuilt
        // somewhere else, so it is the one worth pinning.
        let headers = vec![
            ("Host".to_string(), "api.test".to_string()),
            ("Cookie".to_string(), "a=1".to_string()),
            ("Cookie".to_string(), "b=2".to_string()),
        ];
        let head = message_head("GET /x HTTP/1.1", &headers);
        let whole = render("GET /x HTTP/1.1", &headers, b"body-here", true);
        assert!(whole.starts_with(&head), "the head is a prefix of the whole message");
        assert!(head.contains("Cookie: a=1; b=2"), "cookies folded once: {head}");
        assert_eq!(head.matches("Cookie").count(), 1);
        assert!(head.ends_with("\n\n"), "a head ends with the blank line");
    }

    #[test]
    fn decodes_truncated_gzip_partially() {
        use std::io::Write;
        let text = "abcdefghij".repeat(2000);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(text.as_bytes()).unwrap();
        let full = gz.finish().unwrap();
        let headers = vec![("Content-Encoding".to_string(), "gzip".to_string())];
        let partial = decode_body(&headers, &full[..full.len() / 2]);
        assert!(!partial.is_empty() && text.starts_with(std::str::from_utf8(&partial).unwrap()));
    }

    #[test]
    fn decodes_zstd_response_as_text() {
        // `printf '<html><body>hello zstd</body></html>' | zstd -c`
        let zstd = [
            0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x58, 0x21, 0x01, 0x00, 0x3c, 0x68, 0x74, 0x6d, 0x6c, 0x3e, 0x3c,
            0x62, 0x6f, 0x64, 0x79, 0x3e, 0x68, 0x65, 0x6c, 0x6c, 0x6f, 0x20, 0x7a, 0x73, 0x74, 0x64, 0x3c,
            0x2f, 0x62, 0x6f, 0x64, 0x79, 0x3e, 0x3c, 0x2f, 0x68, 0x74, 0x6d, 0x6c, 0x3e, 0xee, 0x76, 0xb7,
            0xaf,
        ];
        let headers = vec![("Content-Encoding".to_string(), "zstd".to_string())];
        assert_eq!(&*decode_body(&headers, &zstd), b"<html><body>hello zstd</body></html>");
        // And it's shown as text, not a hex dump.
        assert_eq!(body_text(&headers, &zstd), "<html><body>hello zstd</body></html>");
    }

    #[test]
    fn raw_view_shows_bytes_as_is_hex_is_separate() {
        let none: Vec<(String, String)> = vec![];
        let body = b"\x00\x01\x02ABCz";
        // Raw view is the bytes as-is (lossy UTF-8), NOT a hex dump.
        let raw = body_text(&none, body);
        assert!(!raw.contains("00000000  "), "raw is not a hex dump: {raw:?}");
        assert!(raw.contains("ABCz"), "raw keeps the readable bytes: {raw:?}");
        // The hex dump is the separate Pretty (hex) view.
        let hex = hex_view(&none, body);
        assert!(hex.contains("00000000  "), "hex view has an offset column: {hex}");
        assert!(hex.contains("00 01 02 41 42 43 7a"), "hex bytes: {hex}");
        assert!(hex.contains("|...ABCz|"), "ascii column: {hex}");
        // Plain text is shown verbatim.
        assert_eq!(body_text(&none, b"hello world"), "hello world");
    }

    #[test]
    fn body_is_binary_uses_content_type_and_nul() {
        // PDF: ASCII header, no NUL in the first KB -> binary by Content-Type, so the
        // UI offers a hex Pretty view. But the Raw view is still the bytes as-is.
        let pdf = vec![("Content-Type".to_string(), "application/pdf".to_string())];
        let mut body = b"%PDF-1.4\n3 0 obj\n".to_vec();
        body.extend(std::iter::repeat(b'A').take(20_000));
        assert!(body_is_binary(&pdf, &body), "pdf is binary");
        assert!(!body_text(&pdf, &body).contains("00000000  "), "pdf Raw is as-is, not hex");
        assert!(hex_view(&pdf, &body).contains("00000000  "), "pdf hex view is a hex dump");
        // NUL bytes with no Content-Type -> binary.
        let none: Vec<(String, String)> = vec![];
        assert!(body_is_binary(&none, b"\x00\x01\x02abc"), "nul -> binary");
        // JSON / HTML / octet-stream-of-base64-text are not flagged binary.
        let json = vec![("Content-Type".to_string(), "application/json".to_string())];
        assert!(!body_is_binary(&json, b"{\"a\":1}"), "json is text");
        let html = vec![("Content-Type".to_string(), "text/html".to_string())];
        assert!(!body_is_binary(&html, b"<html>ok</html>"), "html is text");
        // A base64 ciphertext body (no NUL, no content-type) stays text/raw.
        assert!(!body_is_binary(&none, b"eyJ1c2VyIjoiYWRtaW4ifQ=="), "base64 text is not binary");
    }

    /// A 1.3 MB upload replayed from History used to arrive at the target as 256 KB of
    /// payload ending in the sentence "[truncated: showing the first 262144 bytes; use
    /// Show all for the rest]", because Send to Repeater seeded the tab from the same
    /// text the pane shows. Nothing reported it: Repeater recomputes Content-Length, so
    /// the short body was correctly sized and the target answered 200.
    ///
    /// Two separate claims, both load bearing. The viewer's renderer keeps its note,
    /// because that is how a pane says the body goes on. The processing renderer carries
    /// no note at any size, because its output is about to become bytes on a wire.
    #[test]
    fn the_renderer_a_replay_uses_never_puts_a_note_in_the_body() {
        use crate::store::Flow;
        use bytes::Bytes;
        use http::{HeaderMap, Method, Uri, Version};

        let uri: Uri = "https://example.com/upload".parse().unwrap();
        let n = 1_300_000;
        let mut flow = Flow::request(1, &Method::POST, &uri, Version::HTTP_11, &HeaderMap::new(), Bytes::from(vec![b'z'; n]));

        // What the pane shows: cut, and saying so.
        let view = request_text(&flow);
        assert!(view.len() < n, "the view is capped: {} bytes", view.len());
        assert!(view.trim_end().ends_with(']'), "the view ends in its truncation note");
        assert!(view.contains("[truncated"), "the view says the body goes on");

        // What a replay sends: whole, and silent about itself.
        let replay = request_text_for_processing(&flow);
        assert!(!replay.contains("[truncated"), "a note would travel as the body's last bytes");
        assert!(!replay.contains("only the first"), "nor the capture-limit wording");
        let body = replay.split_once("\n\n").expect("head and body").1;
        assert_eq!(body.len(), n, "the replay carries every byte of the upload");

        // Capture itself stopping short does not change that. The view gains a SECOND
        // note (the renderer's, then the flow's), and the replay still has none: there
        // is nothing useful to say inside a payload, and `request_stored_partial` is how
        // the UI says it where a person can read it.
        flow.req_truncated = true;
        let cut_view = request_text(&flow);
        assert_eq!(cut_view.matches('[').count(), 2, "both notes are shown: ...{}", &cut_view[cut_view.len() - 160..]);
        let cut_replay = request_text_for_processing(&flow);
        assert!(!cut_replay.contains('['), "still nothing added to the bytes");
        assert_eq!(cut_replay, replay, "the flag changes the view, never the payload");
    }

    #[test]
    fn large_body_is_capped_with_a_note() {
        let none: Vec<(String, String)> = vec![];
        let body = vec![b'A'; VIEW_LIMIT + 5000];
        assert!(view_truncated(&none, &body), "offers Show all");
        let view = body_text(&none, &body);
        assert!(view.contains("[truncated"), "raw view notes truncation: ...{}", &view[view.len() - 80..]);
        // Show all returns the full bytes as-is (no hex).
        assert!(!body_text_impl(&none, &body, true).contains("00000000  "), "Show all is raw, not hex");
    }

    /// `cap` is `offset + maxBytes` from whoever is paging a body, and one caller handed
    /// an MCP client's `offset` through unbounded. At `usize::MAX` the `cap + 1` in here
    /// overflowed and the panic took the whole process with it, which for the MCP server
    /// means every other request on that connection too. The caller bounds its argument
    /// now as well, and that bound alone would hide this: the two are tested apart on
    /// purpose, because a decoder that cannot be asked for an impossible size is the part
    /// that holds no matter who calls it.
    #[test]
    fn an_impossible_cap_is_a_ceiling_rather_than_an_overflow() {
        let plain: Vec<(String, String)> = Vec::new();
        for cap in [usize::MAX, usize::MAX - 1, usize::MAX / 2, VIEW_LIMIT] {
            let (out, more) = decode_body_capped(&plain, b"a short body", cap);
            assert_eq!(out, b"a short body", "cap {cap} changed what came back");
            assert!(!more, "cap {cap} claimed there was more than a 12 byte body");
        }
        // Empty and single-byte bodies go down the same arm, where the arithmetic is.
        assert_eq!(decode_body_capped(&plain, b"", usize::MAX).0, b"");
        assert_eq!(decode_body_capped(&plain, b"x", usize::MAX).0, b"x");

        // And the encoded arm, which reads through a decoder instead of slicing.
        let gz = {
            use flate2::{write::GzEncoder, Compression};
            use std::io::Write;
            let mut e = GzEncoder::new(Vec::new(), Compression::default());
            e.write_all(b"gzipped body").unwrap();
            e.finish().unwrap()
        };
        let headers = vec![("Content-Encoding".to_string(), "gzip".to_string())];
        assert_eq!(decode_body_capped(&headers, &gz, usize::MAX).0, b"gzipped body");

        // The cap still caps, so this is a ceiling and not a removal of one.
        let (short, more) = decode_body_capped(&plain, b"a short body", 4);
        assert_eq!(short, b"a sho", "cap+1 bytes, so the caller can tell there is more");
        assert!(more);
    }

    #[test]
    fn decodes_brotli() {
        // `printf 'hello brotli dari intip' | brotli -c`
        let br = [
            0x0f, 0x0b, 0x80, 0x68, 0x65, 0x6c, 0x6c, 0x6f, 0x20, 0x62, 0x72, 0x6f, 0x74, 0x6c, 0x69,
            0x20, 0x64, 0x61, 0x72, 0x69, 0x20, 0x69, 0x6e, 0x74, 0x69, 0x70, 0x03,
        ];
        let headers = vec![("Content-Encoding".to_string(), "br".to_string())];
        assert_eq!(&*decode_body(&headers, &br), b"hello brotli dari intip");
    }
}
