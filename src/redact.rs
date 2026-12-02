use regex::Regex;
use std::sync::OnceLock;

struct TextPatterns {
    secret_patterns: Vec<Regex>,
    system_msg: Regex,
    user_req_tag: Regex,
    meta_block: Regex,
    md_file_link: Regex,
    md_url_link: Regex,
    collapse_ws: Regex,
}

fn patterns() -> &'static TextPatterns {
    static PATS: OnceLock<TextPatterns> = OnceLock::new();
    PATS.get_or_init(|| {
        let raw_patterns = [
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            r"\bsk-[A-Za-z0-9_\-]{16,}\b",
            r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b",
            r"\bAIza[0-9A-Za-z_\-]{20,}\b",
            r"\bAKIA[0-9A-Z]{16}\b",
            r"\bxox[baprs]-[0-9A-Za-z\-]{10,}\b",
            r"(?i)Bearer\s+[A-Za-z0-9\-._~+/]+=*",
            r"(?i)\b(?:api[_-]?key|access[_-]?token|secret[_-]?key|password|passwd)\s*[:=]\s*['\x22]?[A-Za-z0-9\-._~+/=]{8,}['\x22]?",
        ];
        let secret_patterns = raw_patterns
            .iter()
            .filter_map(|p| Regex::new(p).ok())
            .collect();
        TextPatterns {
            secret_patterns,
            system_msg: Regex::new(r"(?s)<SYSTEM_MESSAGE>.*?</SYSTEM_MESSAGE>").unwrap(),
            user_req_tag: Regex::new(r"(?s)</?(?:USER_REQUEST|USER_SETTINGS_CHANGE)>").unwrap(),
            meta_block: Regex::new(r"(?s)<ADDITIONAL_METADATA>.*?</ADDITIONAL_METADATA>").unwrap(),
            md_file_link: Regex::new(r"\[([^\]]+)\]\((?:file|conversation)://[^)]+\)").unwrap(),
            md_url_link: Regex::new(r"\[([^\]]+)\]\(https?://[^)]+\)").unwrap(),
            collapse_ws: Regex::new(r"[\t\r\n]+").unwrap(),
        }
    })
}

/// Strip transport envelopes (<SYSTEM_MESSAGE>, <ADDITIONAL_METADATA>, etc.) and redact secrets.
pub fn sanitize_text(input: &str) -> String {
    let p = patterns();
    let s = p.system_msg.replace_all(input, "");
    let s = p.meta_block.replace_all(&s, "");
    let s = p.user_req_tag.replace_all(&s, "");
    redact_secrets(s.trim())
}

/// Convert markdown file/URL links to their readable labels and collapse newlines for compact titles/summaries.
pub fn clean_compact_text(input: &str) -> String {
    let p = patterns();
    let s = p.md_file_link.replace_all(input, "$1");
    let s = p.md_url_link.replace_all(&s, "$1");
    let s = p.collapse_ws.replace_all(&s, " ");
    let s = s.replace("**", "").replace('`', "");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Replace secret-looking strings with [REDACTED] before storage or external judge calls.
pub fn redact_secrets(input: &str) -> String {
    let p = patterns();
    let mut out = input.to_string();
    for re in &p.secret_patterns {
        out = re.replace_all(&out, "[REDACTED]").to_string();
    }
    out
}

/// Truncate UTF-8 safely so the resulting string never exceeds `max_chars` characters.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let taken: String = s.chars().take(max_chars - 3).collect();
    format!("{}...", taken.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_api_keys_and_strips_envelopes() {
        let raw = "<USER_REQUEST>\nHere is sk-abc12345678901234567890 and Bearer mysecret.token.123\n</USER_REQUEST>\n<ADDITIONAL_METADATA>now</ADDITIONAL_METADATA>";
        let cleaned = sanitize_text(raw);
        assert!(!cleaned.contains("sk-abc"));
        assert!(!cleaned.contains("mysecret"));
        assert!(!cleaned.contains("ADDITIONAL_METADATA"));
        assert!(cleaned.contains("[REDACTED]"));
    }

    #[test]
    fn cleans_markdown_file_links_and_newlines() {
        let raw = "編集した [GEMINI.md](file:///Users/alice/.gemini/config/GEMINI.md)\nと **確認**";
        let compact = clean_compact_text(raw);
        assert_eq!(compact, "編集した GEMINI.md と 確認");
        assert!(!compact.contains("file://"));
        assert!(!compact.contains('\n'));
    }

    #[test]
    fn truncates_multibyte_safely() {
        assert_eq!(truncate_chars("あいうえおかき", 6), "あいう...");
        assert_eq!(truncate_chars("あいうえお", 3), "あいう");
        assert_eq!(truncate_chars("あいう", 3), "あいう");
    }
}
