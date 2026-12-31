pub const MAX_DIAGNOSTIC_LOG_BYTES: usize = 256 * 1024;

const KEEP_PREFIXES: &[&str] = &["backend event=", "registration ", "config ", "pipe "];

const KEEP_MARKERS: &[&str] = &[
    "offline=1",
    "wait=timeout",
    "context document focus changed",
    "context change preserved",
    "composition terminated unexpectedly",
    "result=unavailable",
    "result=no-current-context",
];

fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn contains_ignore_ascii_case(text: &str, needle: &str) -> bool {
    let h = text.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn ends_with_ignore_ascii_case(text: &str, suffix: &str) -> bool {
    let h = text.as_bytes();
    let s = suffix.as_bytes();
    h.len() >= s.len() && h[h.len() - s.len()..].eq_ignore_ascii_case(s)
}

/// Returns true if any `hr=0x...` token in `message` has the failure bit (bit 31,
/// leading hex digit `8`..=`f`) set.
pub fn has_failed_hresult(message: &str) -> bool {
    const MARKER: &[u8] = b"hr=0x";
    let bytes = message.as_bytes();
    if bytes.len() <= MARKER.len() {
        return false;
    }
    for start in 0..bytes.len() - MARKER.len() {
        if bytes[start..start + MARKER.len()].eq_ignore_ascii_case(MARKER) {
            let digit = bytes[start + MARKER.len()].to_ascii_lowercase();
            if matches!(digit, b'8'..=b'9' | b'a'..=b'f') {
                return true;
            }
        }
    }
    false
}

/// Filters diagnostic log lines so that non-verbose logging records only
/// lifecycle/startup events, abnormal state markers, and failed HRESULTs,
/// keeping per-keystroke raw input and candidate text out of the log.
pub fn should_log_diagnostic(line: &str, verbose: bool) -> bool {
    if verbose {
        return true;
    }
    if KEEP_PREFIXES
        .iter()
        .any(|prefix| starts_with_ignore_ascii_case(line, prefix))
    {
        return true;
    }
    if KEEP_MARKERS
        .iter()
        .any(|marker| contains_ignore_ascii_case(line, marker))
    {
        return true;
    }
    if has_failed_hresult(line) {
        return true;
    }
    let trimmed = line.trim_end_matches(['\r', '\n', ' ']);
    ends_with_ignore_ascii_case(trimmed, "offline")
}

pub fn sanitize_diagnostic_line(message: &str) -> String {
    let trimmed = message.trim_end_matches(['\r', '\n']);
    trimmed
        .chars()
        .map(|ch| if ch == '\r' || ch == '\n' { ' ' } else { ch })
        .collect()
}

/// Formats a redacted worker metric containing only counts and timings, never
/// raw keystrokes or candidate words.
pub fn format_redacted_worker_metric(
    event: &str,
    generation: u64,
    elapsed_ms: u64,
    candidate_count: usize,
    offline: bool,
) -> String {
    let clean_event = sanitize_diagnostic_line(event);
    format!(
        "worker event={clean_event} gen={generation} elapsedMs={elapsed_ms} count={candidate_count} offline={}",
        u8::from(offline)
    )
}
