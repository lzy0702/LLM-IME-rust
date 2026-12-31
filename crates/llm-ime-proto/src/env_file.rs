fn parse_env_lines(content: &str) -> (Vec<&str>, &'static str, bool) {
    let crlf = content.contains("\r\n");
    let ends_with_newline = !content.is_empty() && content.ends_with('\n');
    let eol = if crlf { "\r\n" } else { "\n" };
    // Match std::getline behavior: preserve interior empty lines, drop only trailing split artifact after final '\n'.
    let mut out = Vec::new();
    let trimmed = if ends_with_newline {
        &content[..content.len() - 1]
    } else {
        content
    };
    if !content.is_empty() {
        for raw in trimmed.split('\n') {
            out.push(raw.strip_suffix('\r').unwrap_or(raw));
        }
    }
    (out, eol, ends_with_newline)
}

fn line_matches_key(line: &str, key: &str) -> bool {
    let after_lead = line.trim_start_matches([' ', '\t']);
    let Some(rest) = after_lead.strip_prefix(key) else {
        return false;
    };
    let after_ws = rest.trim_start_matches([' ', '\t']);
    after_ws.starts_with('=')
}

pub fn merge_env_file_lines(content: &str, entries: &[(&str, &str)]) -> String {
    let (raw_lines, eol, ends_with_newline) = parse_env_lines(content);
    let mut lines: Vec<String> = raw_lines.into_iter().map(str::to_string).collect();

    for &(key, value) in entries {
        let mut replaced = false;
        let mut merged = Vec::with_capacity(lines.len() + 1);
        for line in lines {
            if line_matches_key(&line, key) {
                if !replaced {
                    merged.push(format!("{key}={value}"));
                    replaced = true;
                }
                continue;
            }
            merged.push(line);
        }
        if !replaced {
            merged.push(format!("{key}={value}"));
        }
        lines = merged;
    }

    let mut out = lines.join(eol);
    if ends_with_newline || content.is_empty() {
        out.push_str(eol);
    }
    out
}

pub fn remove_env_file_entry(content: &str, key: &str) -> String {
    if content.is_empty() {
        return String::new();
    }
    let (raw_lines, eol, ends_with_newline) = parse_env_lines(content);
    let mut out = String::new();
    for line in raw_lines {
        if line_matches_key(line, key) {
            continue;
        }
        if !out.is_empty() {
            out.push_str(eol);
        }
        out.push_str(line);
    }
    if ends_with_newline {
        out.push_str(eol);
    }
    out
}

pub fn read_env_file_value(content: &str, key: &str) -> String {
    let mut found = String::new();
    let mut first = true;
    for raw in content.split('\n') {
        let mut line = raw.strip_suffix('\r').unwrap_or(raw);
        if first {
            first = false;
            if let Some(stripped) = line.strip_prefix('\u{FEFF}') {
                line = stripped;
            }
        }
        // VBS LoadEnvFile: Trim the line, then Split(line, "=", 2) — key is NOT
        // trimmed around '=' and value keeps any subsequent '='.
        let line = line.trim_matches([' ', '\t']);
        if line.is_empty() {
            continue;
        }
        let Some(eq) = line.find('=') else {
            continue;
        };
        if eq == 0 {
            continue;
        }
        if &line[..eq] == key {
            found = line[eq + 1..].to_string();
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_env_file_value_strips_bom_preserves_eq_spacing_and_last_wins() {
        let content = "\u{FEFF}FOO=first=val\r\n\
                       # comment=ignored\r\n\
                       BAR = spaced\r\n\
                         BAZ=  lead \t\r\n\
                       FOO=second=val=3\r\n\
                       =emptykey\r\n\
                       NOEQUALS\r\n";
        assert_eq!(read_env_file_value(content, "FOO"), "second=val=3");
        // Does NOT trim around '=': "BAR = spaced" has key "BAR ", not "BAR".
        assert_eq!(read_env_file_value(content, "BAR"), "");
        assert_eq!(read_env_file_value(content, "BAR "), " spaced");
        // Whole line trimmed: "  BAZ=  lead \t" -> key "BAZ", value "  lead".
        assert_eq!(read_env_file_value(content, "BAZ"), "  lead");
        assert_eq!(read_env_file_value(content, ""), "");
        assert_eq!(read_env_file_value(content, "MISSING"), "");
    }

    #[test]
    fn read_env_file_value_only_strips_bom_on_first_line() {
        let content = "A=1\n\u{FEFF}B=2\n";
        assert_eq!(read_env_file_value(content, "A"), "1");
        assert_eq!(read_env_file_value(content, "B"), "");
        assert_eq!(read_env_file_value(content, "\u{FEFF}B"), "2");
    }

    #[test]
    fn merge_env_file_lines_preserves_comments_crlf_and_deduplicates() {
        let content = "# header\r\n\r\n  FOO = old\r\nBAR=keep\r\nFOO=dup\r\n";
        let merged = merge_env_file_lines(content, &[("FOO", "new"), ("BAZ", "added")]);
        assert_eq!(merged, "# header\r\n\r\nFOO=new\r\nBAR=keep\r\nBAZ=added\r\n");
    }

    #[test]
    fn merge_env_file_lines_preserves_lf_and_missing_trailing_newline() {
        let content = "A=1\nB=2";
        assert_eq!(merge_env_file_lines(content, &[("A", "9")]), "A=9\nB=2");
        assert_eq!(merge_env_file_lines("", &[("A", "1")]), "A=1\n");
    }

    #[test]
    fn remove_env_file_entry_preserves_style_and_drops_duplicates() {
        let content = "# top\r\n  KEY = 1\r\nOTHER=2\r\nKEY=3\r\n";
        assert_eq!(remove_env_file_entry(content, "KEY"), "# top\r\nOTHER=2\r\n");
        assert_eq!(remove_env_file_entry("", "KEY"), "");
        assert_eq!(remove_env_file_entry("A=1\nB=2", "A"), "B=2");
    }
}
