//! Sending a request the operator composed (Repeater, Intruder) and recording the
//! exchange as a flow.
//!
//! Engine-side on purpose: the MCP tool surface sends through exactly this path, so a
//! request made by an agent is recorded the same way as one made in the window.

use std::time::Instant;

use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Uri, Version};
use serde::Serialize;

use crate::{
    body::{self, CAPTURE_LIMIT},
    brand, proxy, raw,
    session::CmdResult,
    store,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepeaterResponse {
    pub status: u16,
    pub duration_ms: u64,
    pub length: usize,
    pub response_raw: String,
    pub response_image: Option<String>,
    /// The request actually sent when a repeater-scope extension changed it (the
    /// typed request stays in the editor as the "original").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_final: Option<String>,
    /// The response before a repeater-scope extension transformed it, so the UI can
    /// offer an Original view next to the transformed ("final") one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_original: Option<String>,
    /// The History flow this send was recorded as, when it was recorded.
    ///
    /// Set by `send_recorded`. The id is allocated before the request goes out, but the
    /// row is written by a background thread, so a reader can briefly be ahead of the
    /// write; `Store::peek_id` is how a caller tells "still being written" from "never
    /// existed". `flow_ts` pins the citation in time, because ids are reseeded when
    /// History is emptied and can be handed out again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flow_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flow_ts: Option<u64>,
}

/// A recorded flow's message versions, including the lazy "decoded" one: when a
/// `decode_*` extension is active and this host is in scope, the readable form is
/// computed on demand and offered as the Extension version alongside the real (wire)
/// message. The wire bytes stay canonical and nothing is persisted; this only makes an
/// encrypted or encoded body readable.
///
/// Shared by the UI (`get_flow`) and the MCP server (`history_get`), so an agent reading
/// a flow sees exactly the versions the window shows. Without that, an encrypted API is
/// legible on screen and opaque over MCP.
pub fn flow_variants(ctx: &std::sync::Arc<proxy::Ctx>, f: &store::Flow) -> store::FlowVariants {
    let mut variants = f.variants.clone();
    if !ctx.extensions.active() || !ctx.scope.contains(&f.summary.host) {
        return variants;
    }
    let hc = || crate::extensions::HookCtx {
        host: f.summary.host.clone(),
        path: f.summary.path.clone(),
        flow_id: Some(f.summary.id),
        edited: false,
    };
    if variants.req_extension.is_none() {
        let txt = raw::request_text_for_processing(f);
        if let Some(out) = ctx.extensions.decode(crate::extensions::Phase::Request, txt.as_bytes(), crate::extensions::Surface::Proxy, &hc()) {
            variants.req_extension = Some(String::from_utf8_lossy(&out).replace("\r\n", "\n"));
        }
    }
    if variants.res_extension.is_none() && !f.res_headers.is_empty() {
        let txt = raw::response_text_for_processing(f);
        if let Some(out) = ctx.extensions.decode(crate::extensions::Phase::Response, txt.as_bytes(), crate::extensions::Surface::Proxy, &hc()) {
            variants.res_extension = Some(String::from_utf8_lossy(&out).replace("\r\n", "\n"));
        }
    }
    variants
}

/// Build and send; if an HTTP/2 attempt fails (some servers mishandle h2), retry
/// once over HTTP/1.1 so a usable response still comes back.
///
/// `ext` runs the extensions scoped to that surface: the request is transformed before
/// it is sent (returned as `request_final`) and the response after it arrives
/// (`response_original` keeps what arrived), so Repeater / Intruder can show Final vs
/// Original like History does. Pass `Some(Surface::Repeater)` for interactive Repeater
/// sends and `Some(Surface::Intruder)` for attack requests; `None` skips the per-request
/// Python round-trip (programmatic one-offs that opted out).
pub async fn send_with_fallback(ctx: &std::sync::Arc<proxy::Ctx>, target: &str, raw: &str, auto_length: bool, ext: Option<crate::extensions::Surface>) -> CmdResult<RepeaterResponse> {
    let host = host_of_target(target);
    let path = start_line_path(raw);
    // No flow id: these sends keep their own tab/run history and are not rows in
    // History at all, so there is no row for an extension to name.
    let sent = if let Some(s) = ext { ext_request(ctx, raw, &host, &path, s, None).await } else { None };
    let sent_raw = sent.as_deref().unwrap_or(raw);
    let (request, proto) = repeater_request(target, sent_raw, auto_length, None)?;
    let mut result = repeater_exchange(ctx, request, proto, ext, &host, &path).await;
    if result.is_err() && proto == proxy::Proto::PreferHttp2 {
        if let Ok((request, _)) = repeater_request(target, sent_raw, auto_length, Some(proxy::Proto::Http1)) {
            let retry = repeater_exchange(ctx, request, proxy::Proto::Http1, ext, &host, &path).await;
            if retry.is_ok() {
                result = retry;
            }
        }
    }
    // Surface the transformed request that was actually sent (typed one stays in the
    // editor). The runner serializes with CRLF; the editor/viewer use LF.
    if let (Ok(res), Some(_)) = (&mut result, &sent) {
        res.request_final = Some(sent_raw.replace("\r\n", "\n"));
    }
    result
}

/// A recorded Repeater-scoped send. Only the tests call this directly; `send_raw`
/// goes through `send_and_record_ext` so a tab in raw mode can skip extensions.
#[cfg(test)]
pub async fn send_and_record(ctx: &std::sync::Arc<proxy::Ctx>, tab: u64, target: &str, raw: &str, auto_length: bool) -> CmdResult<RepeaterResponse> {
    send_and_record_ext(ctx, tab, target, raw, auto_length, Some(crate::extensions::Surface::Repeater)).await
}

/// As `send_and_record`, but the caller picks the extension surface (or `None` to skip
/// extensions entirely, which is what a Repeater tab in raw mode asks for).
pub async fn send_and_record_ext(
    ctx: &std::sync::Arc<proxy::Ctx>,
    tab: u64,
    target: &str,
    raw: &str,
    auto_length: bool,
    ext: Option<crate::extensions::Surface>,
) -> CmdResult<RepeaterResponse> {
    // An unparseable request is rejected before anything is recorded; only real
    // sends (including failed ones) end up in the tab's history.
    repeater_request(target, raw, auto_length, None)?;
    let result = send_with_fallback(ctx, target, raw, auto_length, ext).await;
    record_repeater_history(ctx, tab, target, raw, &result);
    result
}

/// Append a send (success or failure) to a Repeater tab's history.
pub fn record_repeater_history(ctx: &proxy::Ctx, tab: u64, target: &str, raw: &str, result: &CmdResult<RepeaterResponse>) {
    let mut entry = store::RepeaterEntry {
        id: 0,
        tab_id: tab,
        ts: store::now_ms(),
        target: target.to_string(),
        raw: raw.to_string(),
        status: 0,
        duration_ms: 0,
        length: 0,
        response_raw: String::new(),
        error: None,
    };
    match result {
        Ok(res) => {
            entry.status = res.status;
            entry.duration_ms = res.duration_ms;
            entry.length = res.length;
            entry.response_raw = res.response_raw.clone();
        }
        Err(e) => entry.error = Some(e.clone()),
    }
    if let Err(e) = ctx.store.push_repeater(&entry) {
        eprintln!("[repeater] history: {e:#}");
    }
}

/// Build and send without recording and without extensions. Used for programmatic
/// one-offs that opt out of the per-request Python round-trip (see `send_and_record`
/// for Repeater and `intruder_send` for Intruder, which do apply extensions).
pub async fn repeater_send(ctx: &std::sync::Arc<proxy::Ctx>, target: &str, raw: &str, auto_length: bool) -> CmdResult<RepeaterResponse> {
    send_with_fallback(ctx, target, raw, auto_length, None).await
}

/// Resolve the absolute URL for a raw request against `target` (as repeater does).
pub fn resolve_uri(target: &str, req_target: &str) -> Result<Uri, String> {
    let url = if req_target.starts_with("http://") || req_target.starts_with("https://") {
        req_target.to_string()
    } else {
        format!("{}{}", target.trim().trim_end_matches('/'), req_target)
    };
    url.parse().map_err(|e| format!("Invalid URL {url:?}: {e}"))
}

/// Build the request-side Flow (method/uri/version/headers/body) from a raw
/// request, so a tool-driven send can be recorded in History.
/// The request target exactly as the start line writes it, without parsing the whole
/// message. `ctx.path` is then populated on every surface, so an extension's scope
/// checks and its log lines read the same wherever it runs.
pub fn start_line_path(raw: &str) -> String {
    raw.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("").to_string()
}

pub fn request_flow(ctx: &proxy::Ctx, target: &str, raw: &str) -> CmdResult<store::Flow> {
    let (id, gen) = ctx.store.next_id_at();
    request_flow_as(target, raw, id, gen)
}

/// The same row, built from an id that has already been minted.
///
/// `send_recorded` needs this. It has to name the row BEFORE the extension hooks run,
/// so a hook can be told which History row it is about to rewrite, and then rebuild the
/// row from whatever those hooks produced. Those two have to be one row, not two.
pub fn request_flow_as(target: &str, raw: &str, id: u64, gen: u64) -> CmdResult<store::Flow> {
    let parsed = raw::parse_request(raw).map_err(|e| e.to_string())?;
    let uri = resolve_uri(target, &parsed.target)?;
    let method = Method::from_bytes(parsed.method.as_bytes()).map_err(|e| e.to_string())?;
    let version = if parsed.version.starts_with("HTTP/2") { Version::HTTP_2 } else { Version::HTTP_11 };
    let mut headers = HeaderMap::new();
    for (k, v) in &parsed.headers {
        if let (Ok(name), Ok(val)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
            headers.append(name, val);
        }
    }
    let body = raw::restore_crlf(&parsed.body, None, &parsed.headers);
    Ok(store::Flow::request(id, &method, &uri, version, &headers, body).at(gen))
}

/// Send a request AND record it in History (the flows table), so MCP/tool-driven
/// traffic shows up in the History tab alongside proxied traffic and persists in
/// the .ngintip. The real response bytes/headers are recorded (or the error). When
/// `tab` is given, the send is also appended to that Repeater tab's history.
pub async fn send_recorded(ctx: &std::sync::Arc<proxy::Ctx>, tab: Option<u64>, target: &str, raw: &str, auto_length: bool) -> CmdResult<RepeaterResponse> {
    // Repeater-scope extensions transform the request before it is sent; History
    // then shows the sent (transformed) request with the typed one under "Original".
    let host = host_of_target(target);
    // Built from the typed request first. That mints the id and proves the request
    // parses before any hook is told an id for it, so a hook is never handed the number
    // of a row that then fails to exist.
    let typed = request_flow(ctx, target, raw)?;
    let (flow_id, gen, ts) = (typed.summary.id, typed.gen, typed.summary.ts);
    let path = typed.summary.path.clone();
    let sent = ext_request(ctx, raw, &host, &path, crate::extensions::Surface::Repeater, Some(flow_id)).await;
    let sent_raw = sent.as_deref().unwrap_or(raw);
    let mut flow = match &sent {
        // The hooks rewrote it, so the row has to be the version that goes on the wire.
        // Same id, same generation, same timestamp: this is one send, not two.
        Some(_) => {
            let mut f = request_flow_as(target, sent_raw, flow_id, gen)?;
            f.summary.ts = ts;
            f.variants.req_original = Some(raw.to_string());
            f
        }
        None => typed,
    };
    // Captured before `flow` is moved into the recorder below, so the caller can be
    // handed the id and read the exchange back instead of guessing which row was its own.
    let (recorded_id, recorded_ts) = (flow.summary.id, flow.summary.ts);
    let (request, proto) = repeater_request(target, sent_raw, auto_length, None)?;

    let started = Instant::now();
    let mut outcome = exchange_parts(ctx, request, proto).await;
    if outcome.is_err() && proto == proxy::Proto::PreferHttp2 {
        if let Ok((req2, _)) = repeater_request(target, sent_raw, auto_length, Some(proxy::Proto::Http1)) {
            let retry = exchange_parts(ctx, req2, proxy::Proto::Http1).await;
            if retry.is_ok() {
                outcome = retry;
            }
        }
    }
    let dur = started.elapsed().as_millis() as u64;
    let result = match outcome {
        Ok((parts, bytes, truncated)) => {
            // Repeater-scope response extensions (e.g. decrypt) before display/record.
            let (parts, bytes, res_original) =
                match ext_response(ctx, &parts, &bytes, &host, &path, crate::extensions::Surface::Repeater, Some(flow_id)).await {
                Some((p, b, original)) => {
                    flow.variants.res_original = Some(original.clone());
                    (p, b, Some(original))
                }
                None => (parts, bytes, None),
            };
            flow.set_response(parts.status, parts.version, &parts.headers, bytes.clone());
            flow.summary.duration_ms = dur;
            ctx.record_flow(flow);
            let mut res = build_response(&parts, &bytes, truncated, dur);
            // Hand back both versions, as `send_with_fallback` does for the UI: the
            // caller (the MCP server) otherwise only ever sees the transformed message
            // and cannot tell what actually crossed the wire.
            res.response_original = res_original;
            if sent.is_some() {
                res.request_final = Some(sent_raw.replace("\r\n", "\n"));
            }
            res.flow_id = Some(recorded_id);
            res.flow_ts = Some(recorded_ts);
            Ok(res)
        }
        Err(e) => {
            flow.set_error(e.clone());
            flow.summary.duration_ms = dur;
            ctx.record_flow(flow);
            Err(e)
        }
    };
    if let Some(tab) = tab {
        record_repeater_history(ctx, tab, target, raw, &result);
    }
    result
}

/// Connection-specific headers HTTP/2 forbids (RFC 9113 §8.2.2). Sending any of
/// them over h2 makes the server reset the stream with a protocol error, so they
/// must be dropped for h2 requests (`te: trailers` is the only exception, but we
/// don't do trailers, so we drop it too).
pub fn h2_forbidden_header(name: &str) -> bool {
    const FORBIDDEN: [&str; 6] = ["connection", "keep-alive", "proxy-connection", "transfer-encoding", "upgrade", "te"];
    FORBIDDEN.iter().any(|f| name.eq_ignore_ascii_case(f))
}

/// The request line's version picks the protocol: `HTTP/2` offers h2 (falling
/// back to HTTP/1.1 if the server doesn't support it), anything else is HTTP/1.1.
/// `force` overrides that (used to retry over HTTP/1.1 when h2 fails).
pub fn repeater_request(
    target: &str,
    raw: &str,
    auto_length: bool,
    force: Option<proxy::Proto>,
) -> CmdResult<(Request<body::Body>, proxy::Proto)> {
    let req = raw::parse_request(raw).map_err(|e| e.to_string())?;

    let url = if req.target.starts_with("http://") || req.target.starts_with("https://") {
        req.target.clone()
    } else {
        format!("{}{}", target.trim().trim_end_matches('/'), req.target)
    };
    let uri: Uri = url.parse().map_err(|e| format!("Invalid URL {url:?}: {e}"))?;
    let method = Method::from_bytes(req.method.as_bytes()).map_err(|e| e.to_string())?;
    let proto = force.unwrap_or(if req.version.starts_with("HTTP/2") {
        proxy::Proto::PreferHttp2
    } else {
        proxy::Proto::Http1
    });
    let h2 = proto == proxy::Proto::PreferHttp2;
    let authority = uri.authority().map(|a| a.as_str().to_ascii_lowercase());

    // Bodies copied from History are shown decoded, and the editor only makes `\n`.
    let body = raw::restore_crlf(&req.body, None, &req.headers);
    let keep_encoding = raw::matches_encoding(&req.headers, &body);

    let mut builder = Request::builder().method(method).uri(uri);
    let mut had_length = false;
    for (k, v) in &req.headers {
        if k.eq_ignore_ascii_case("content-length") {
            had_length = true;
            // With auto on we recompute below; with it off, keep it as written.
            if auto_length {
                continue;
            }
        }
        if !keep_encoding && k.eq_ignore_ascii_case("content-encoding") {
            continue;
        }
        // HTTP/2 rejects connection-specific headers with a protocol error.
        if h2 && h2_forbidden_header(k) {
            continue;
        }
        // On HTTP/2 the host travels as :authority; a matching Host is redundant.
        if h2 && k.eq_ignore_ascii_case("host") && authority.as_deref() == Some(v.trim().to_ascii_lowercase().as_str()) {
            continue;
        }
        builder = builder.header(k.as_str(), v.as_str());
    }
    // Recompute so edits to the body don't desync the length (unless the user
    // turned auto off, in which case their Content-Length is kept verbatim above).
    if auto_length && (had_length || !body.is_empty()) {
        builder = builder.header("content-length", body.len());
    }
    let request = builder
        .body(body::full(body))
        .map_err(|e| e.to_string())?;
    Ok((request, proto))
}

/// Send a request and collect the response into its parts + (possibly truncated)
/// body bytes. The raw response bytes are preserved so callers can both display
/// them and record the real Flow.
pub async fn exchange_parts(
    ctx: &proxy::Ctx,
    request: Request<body::Body>,
    proto: proxy::Proto,
) -> CmdResult<(http::response::Parts, bytes::Bytes, bool)> {
    let res = ctx.send(request, proto).await.map_err(|e| format!("{e:#}"))?;
    let (parts, body) = res.into_parts();
    let (bytes, truncated) = body::collect_limited(body, CAPTURE_LIMIT)
        .await
        .map_err(|e| e.to_string())?;
    Ok((parts, bytes, truncated))
}

/// Build the display-oriented RepeaterResponse from collected response parts.
pub fn build_response(
    parts: &http::response::Parts,
    bytes: &bytes::Bytes,
    truncated: bool,
    duration_ms: u64,
) -> RepeaterResponse {
    let start_line = format!(
        "{} {} {}",
        store::fmt_version(parts.version),
        parts.status.as_u16(),
        parts.status.canonical_reason().unwrap_or("")
    );
    let headers = store::header_vec(&parts.headers);
    let mut response_raw = raw::message_text(start_line.trim_end(), &headers, bytes);
    if truncated {
        response_raw.push_str(&format!("\n\n[{}: response over {} MB; the rest was not read]", brand::NAME, CAPTURE_LIMIT >> 20));
    }
    RepeaterResponse {
        status: parts.status.as_u16(),
        duration_ms,
        length: bytes.len(),
        response_raw,
        response_image: raw::image_data_url(&headers, bytes),
        request_final: None,
        flow_id: None,
        flow_ts: None,
        response_original: None,
    }
}

pub fn header_map(pairs: &[(String, String)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (k, v) in pairs {
        if let (Ok(name), Ok(val)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
            map.append(name, val);
        }
    }
    map
}

/// The authority (host[:port]) of a Repeater target URL, for the hook ctx.
pub fn host_of_target(target: &str) -> String {
    target
        .parse::<Uri>()
        .ok()
        .and_then(|u| u.authority().map(|a| a.as_str().to_string()))
        .unwrap_or_default()
}

pub async fn repeater_exchange(
    ctx: &std::sync::Arc<proxy::Ctx>,
    request: Request<body::Body>,
    proto: proxy::Proto,
    ext: Option<crate::extensions::Surface>,
    host: &str,
    path: &str,
) -> CmdResult<RepeaterResponse> {
    let started = Instant::now();
    let (parts, bytes, truncated) = exchange_parts(ctx, request, proto).await?;
    let dur = started.elapsed().as_millis() as u64;
    // Surface-scoped response extensions (e.g. decrypt) before display; the arrived
    // response is kept as `response_original` so the UI can show Original vs Final.
    if let Some(s) = ext {
        if let Some((p, b, original)) = ext_response(ctx, &parts, &bytes, host, path, s, None).await {
            let mut res = build_response(&p, &b, truncated, dur);
            res.response_original = Some(original);
            return Ok(res);
        }
    }
    Ok(build_response(&parts, &bytes, truncated, dur))
}

/// Repeater-scope extensions applied to the request text before it is sent. Returns
/// the transformed raw when an extension changed it.
pub async fn ext_request(
    ctx: &std::sync::Arc<proxy::Ctx>,
    raw: &str,
    host: &str,
    path: &str,
    surface: crate::extensions::Surface,
    flow_id: Option<u64>,
) -> Option<String> {
    if !ctx.extensions.active() {
        return None;
    }
    let ext = ctx.clone();
    let cur = raw.as_bytes().to_vec();
    let host = host.to_string();
    let path = path.to_string();
    let out = tokio::task::spawn_blocking(move || {
        // Outgoing request: process (wire edits) then encode (e.g. encrypt the body you
        // typed as plaintext). A Repeater / Intruder send is always treated as edited.
        let mut buf = cur;
        let mut changed = false;
        // `flow_id` is Some only where this send really becomes a History row, which
        // today is `send_recorded` (repeater_send over MCP). The UI Repeater and
        // Intruder keep their own history and are not rows in History at all, so they
        // pass None rather than point an extension at somebody else's row.
        if let Some(p) = ext.extensions.transform(
            crate::extensions::Phase::Request,
            &buf,
            surface,
            &crate::extensions::HookCtx { host: host.clone(), path: path.clone(), flow_id, ..Default::default() },
        ) {
            buf = p;
            changed = true;
        }
        let hc = crate::extensions::HookCtx { host, path, flow_id, edited: true, ..Default::default() };
        if let Some(e) = ext.extensions.encode(crate::extensions::Phase::Request, &buf, surface, &hc) {
            buf = e;
            changed = true;
        }
        changed.then_some(buf)
    })
    .await
    .ok()
    .flatten()?;
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Repeater-scope extensions applied to a response. Returns (new parts, new body, the
/// pre-transform raw text) when an extension changed it.
pub async fn ext_response(
    ctx: &std::sync::Arc<proxy::Ctx>,
    parts: &http::response::Parts,
    bytes: &bytes::Bytes,
    host: &str,
    path: &str,
    surface: crate::extensions::Surface,
    flow_id: Option<u64>,
) -> Option<(http::response::Parts, bytes::Bytes, String)> {
    if !ctx.extensions.active() {
        return None;
    }
    let start = format!(
        "{} {} {}",
        store::fmt_version(parts.version),
        parts.status.as_u16(),
        parts.status.canonical_reason().unwrap_or("")
    );
    let headers = store::header_vec(&parts.headers);
    let original = raw::message_text(start.trim_end(), &headers, bytes);
    let ext = ctx.clone();
    let cur = original.clone().into_bytes();
    let host = host.to_string();
    let path = path.to_string();
    let out = tokio::task::spawn_blocking(move || {
        // Arrived response: process (wire edits) then decode (e.g. decrypt) for display.
        // The pre-transform text is kept as Original by the caller. A response has no
        // Host header or path of its own, so the request's are passed in ctx: for the
        // extension's scope, and so both halves of one exchange name the same flow.
        let mut buf = cur;
        let mut changed = false;
        if let Some(p) = ext.extensions.transform(
            crate::extensions::Phase::Response,
            &buf,
            surface,
            &crate::extensions::HookCtx { host: host.clone(), path: path.clone(), flow_id, ..Default::default() },
        ) {
            buf = p;
            changed = true;
        }
        let hc = crate::extensions::HookCtx { host, path, flow_id, ..Default::default() };
        if let Some(d) = ext.extensions.decode(crate::extensions::Phase::Response, &buf, surface, &hc) {
            buf = d;
            changed = true;
        }
        changed.then_some(buf)
    })
    .await
    .ok()
    .flatten()?;
    let parsed = raw::parse_response(&String::from_utf8_lossy(&out)).ok()?;
    let mut new_parts = http::Response::new(()).into_parts().0;
    new_parts.status = http::StatusCode::from_u16(parsed.status).unwrap_or(parts.status);
    new_parts.version = parts.version;
    new_parts.headers = header_map(&parsed.headers);
    Some((new_parts, parsed.body, original))
}
