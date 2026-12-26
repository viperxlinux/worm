//! Diagnostics: every compile-time and runtime problem is a `Diag` with a
//! stable code, a precise span, a help text and (when possible) a
//! machine-applicable fix. They render either for humans or as JSON.

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Span {
        Span { start, end }
    }
    pub fn to(self, other: Span) -> Span {
        Span { start: self.start, end: other.end.max(self.start) }
    }
}

/// Separates a private function's name from the tag of its file in the
/// program-wide name. Never shown: see `clean`.
pub const PRIVATE_MARK: char = '\u{1}';

/// `text` without the file tags of private function names.
pub fn clean(text: &str) -> String {
    if !text.contains(PRIVATE_MARK) {
        return text.to_string();
    }
    let mut out = String::new();
    let mut skipping = false;
    for c in text.chars() {
        if c == PRIVATE_MARK {
            skipping = true;
        } else if !(skipping && c.is_ascii_digit()) {
            skipping = false;
            out.push(c);
        }
    }
    out
}

#[derive(Clone, Debug)]
pub struct Fix {
    pub span: Span,
    pub replacement: String,
    /// Safe fixes cannot change what the program means and are applied by
    /// `worm fix`. Guesses (typo corrections) are only suggested.
    pub safe: bool,
}

#[derive(Clone, Debug)]
pub struct Diag {
    pub code: &'static str,
    pub message: String,
    pub span: Span,
    pub label: String,
    pub help: Option<String>,
    pub fix: Option<Fix>,
    /// Runtime errors: the chain of calls that led here, innermost first
    /// (function name, position of the call).
    pub trace: Vec<(String, Span)>,
    /// `trace` rendered as text by the driver, which knows the file names.
    pub notes: Vec<String>,
}

impl Diag {
    pub fn new(code: &'static str, span: Span, message: impl Into<String>) -> Diag {
        Diag { code, message: message.into(), span, label: String::new(), help: None, fix: None, trace: vec![], notes: vec![] }
    }
    pub fn label(mut self, s: impl Into<String>) -> Diag {
        self.label = s.into();
        self
    }
    pub fn help(mut self, s: impl Into<String>) -> Diag {
        self.help = Some(s.into());
        self
    }
    pub fn fix(mut self, span: Span, replacement: impl Into<String>) -> Diag {
        self.fix = Some(Fix { span, replacement: replacement.into(), safe: true });
        self
    }
    /// A likely correction that still needs a decision (e.g. a typo guess).
    pub fn guess(mut self, span: Span, replacement: impl Into<String>) -> Diag {
        self.fix = Some(Fix { span, replacement: replacement.into(), safe: false });
        self
    }
}

/// 1-based (line, column); columns count characters.
pub fn line_col(src: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(src.len());
    let (mut line, mut col) = (1, 1);
    for (i, ch) in src.char_indices() {
        if i >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

pub fn render_human(d: &Diag, file: &str, src: &str) -> String {
    let (line, col) = line_col(src, d.span.start);
    let mut out = format!("error[{}]: {}\n  --> {}:{}:{}\n", d.code, d.message, file, line, col);
    if let Some(text) = src.lines().nth(line - 1) {
        let text = text.replace('\t', " ");
        let width = text.chars().count();
        let start = d.span.start.min(src.len());
        let end = d.span.end.min(src.len()).max(start);
        let span_chars = src
            .get(start..end)
            .map(|s| s.chars().take_while(|c| *c != '\n').count())
            .unwrap_or(1);
        let room = width.saturating_sub(col - 1).max(1);
        let carets = span_chars.max(1).min(room);
        let num = line.to_string();
        let pad = " ".repeat(num.len());
        let mark = format!("{}{} {}", " ".repeat(col - 1), "^".repeat(carets), d.label);
        out += &format!(" {pad} |\n {num} | {text}\n {pad} | {}\n", mark.trim_end());
    }
    if let Some(h) = &d.help {
        for (i, l) in h.lines().enumerate() {
            out += &format!("   {} {}\n", if i == 0 { "= help:" } else { "       " }, l);
        }
    }
    for n in &d.notes {
        out += &format!("   = trace: {n}\n");
    }
    if let Some(f) = &d.fix {
        let (fl, fc) = line_col(src, f.span.start);
        let what = if f.replacement.is_empty() {
            "delete this".to_string()
        } else if f.span.start == f.span.end {
            format!("insert `{}`", f.replacement)
        } else {
            format!("replace with `{}`", f.replacement)
        };
        let tag = if f.safe { "fix:  " } else { "maybe:" };
        out += &format!("   = {tag} {what} at {fl}:{fc}\n");
    }
    out
}

pub fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub fn to_json(d: &Diag, file: &str, src: &str) -> String {
    let (l, c) = line_col(src, d.span.start);
    let (el, ec) = line_col(src, d.span.end.max(d.span.start));
    let help = d.help.as_ref().map(|h| json_str(h)).unwrap_or_else(|| "null".into());
    let fix = match &d.fix {
        None => "null".to_string(),
        Some(f) => {
            let (fl, fc) = line_col(src, f.span.start);
            let (fel, fec) = line_col(src, f.span.end.max(f.span.start));
            format!(
                "{{\"line\":{fl},\"col\":{fc},\"end_line\":{fel},\"end_col\":{fec},\"start\":{},\"end\":{},\"safe\":{},\"replacement\":{}}}",
                f.span.start,
                f.span.end,
                f.safe,
                json_str(&f.replacement)
            )
        }
    };
    format!(
        "{{\"code\":{},\"severity\":\"error\",\"message\":{},\"file\":{},\"line\":{l},\"col\":{c},\"end_line\":{el},\"end_col\":{ec},\"label\":{},\"help\":{help},\"fix\":{fix},\"trace\":[{}]}}",
        json_str(d.code),
        json_str(&d.message),
        json_str(file),
        json_str(&d.label),
        d.notes.iter().map(|n| json_str(n)).collect::<Vec<_>>().join(","),
    )
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Closest candidate to `name`, if it is close enough to be a likely typo.
pub fn suggest<'a>(name: &str, candidates: impl Iterator<Item = &'a str>) -> Option<String> {
    let limit = (name.chars().count() / 3).max(1);
    let mut best: Option<(usize, &str)> = None;
    for c in candidates {
        if c == name {
            continue;
        }
        let d = levenshtein(&name.to_lowercase(), &c.to_lowercase());
        if d <= limit && best.map_or(true, |(bd, bc)| d < bd || (d == bd && c < bc)) {
            best = Some((d, c));
        }
    }
    best.map(|(_, c)| c.to_string())
}
