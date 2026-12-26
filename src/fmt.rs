//! `worm fmt`: one canonical layout, so that two agents editing the same
//! file do not produce diffs made of whitespace.
//!
//! The formatter only moves whitespace that has no meaning: indentation,
//! trailing blanks and runs of empty lines. It never joins or splits lines
//! (line ends are significant in Worm) and never touches what is inside a
//! line, so comments and string contents are safe. As a last check it lexes
//! the result and refuses to return it unless the tokens are unchanged.

use crate::lexer::{lex, skip_string, StrPart, Tok};

const INDENT: &str = "    ";

/// Bracket structure of one line, ignoring strings and comments.
struct Shape {
    /// Closing brackets before anything else on the line.
    leading_closers: usize,
    /// Brackets after the leading closers, in order: true opens, false closes.
    events: Vec<bool>,
    /// Last piece of code on the line (empty for blank and comment lines).
    last: String,
    /// First word of code on the line.
    first: String,
}

fn shape(line: &str) -> Shape {
    let b = line.as_bytes();
    let (mut i, mut leading, mut at_start) = (0usize, 0usize, true);
    let mut events = Vec::new();
    let mut code_end = 0;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => break,
            b'"' => {
                i = skip_string(b, i).unwrap_or(b.len());
                at_start = false;
                code_end = i;
                continue;
            }
            b'`' => {
                i = (i + 1..b.len()).find(|&j| b[j] == b'`').map_or(b.len(), |j| j + 1);
                at_start = false;
                code_end = i;
                continue;
            }
            b'{' | b'(' | b'[' => {
                events.push(true);
                at_start = false;
            }
            b'}' | b')' | b']' => {
                if at_start {
                    leading += 1;
                } else {
                    events.push(false);
                }
            }
            b' ' | b'\t' => {
                i += 1;
                continue;
            }
            _ => at_start = false,
        }
        i += 1;
        code_end = i;
    }
    let code = line[..code_end].trim();
    let last = code.rsplit(|c: char| c.is_whitespace()).next().unwrap_or("").to_string();
    let first: String = code.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.').collect();
    Shape { leading_closers: leading, events, last, first }
}

/// Does a line ending in `last` continue on the next line?
fn continues(last: &str) -> bool {
    const OPS: &[&str] = &["+", "-", "*", "/", "%", "&&", "||", "==", "!=", "<", "<=", ">", ">=", "=", "+=", "-=", "*=", "/=", "->", "=>"];
    OPS.contains(&last)
}

pub fn format(src: &str) -> Result<String, String> {
    let mut out = String::with_capacity(src.len());
    // For every open bracket, the indentation level of the line that opened
    // it. What it contains sits one level deeper and its closing bracket
    // returns to that level, however many brackets the line opened.
    let mut open: Vec<usize> = Vec::new();
    let mut blank_pending = false;
    let mut prev_continues = false;
    for raw in src.lines() {
        let line = raw.trim();
        if line.is_empty() {
            blank_pending = !out.is_empty();
            continue;
        }
        let s = shape(line);
        let is_code = !s.last.is_empty();
        let mut level = open.last().map_or(0, |l| l + 1);
        for _ in 0..s.leading_closers {
            if let Some(l) = open.pop() {
                level = l;
            }
        }
        // Contract clauses, method chains and lines continuing an operator
        // hang one level under the line they belong to.
        let clause = open.is_empty() && (s.first == "requires" || s.first == "ensures");
        if clause || s.first.starts_with('.') || (prev_continues && s.leading_closers == 0) {
            level += 1;
        }
        if blank_pending && !out.ends_with("{\n") && s.leading_closers == 0 {
            out.push('\n');
        }
        blank_pending = false;
        for _ in 0..level {
            out.push_str(INDENT);
        }
        out.push_str(line);
        out.push('\n');
        let before = open.len();
        // A bracket opened after this line closed one from an earlier line
        // (`b: Int) -> Int {`) belongs to the construct that began there.
        let mut home = level;
        for opens in &s.events {
            if *opens {
                open.push(home);
            } else if let Some(l) = open.pop() {
                home = home.min(l);
            }
        }
        if is_code {
            // An operator at the end of a line that also opened a bracket
            // is already indented by that bracket.
            prev_continues = continues(&s.last) && open.len() <= before;
        }
    }
    // Safety net: the program must be token-for-token the same.
    let kinds = |text: &str| -> Vec<Tok> {
        let mut toks: Vec<Tok> = lex(text, 0, &mut Vec::new()).into_iter().map(|t| t.tok).collect();
        for t in &mut toks {
            if let Tok::Str(parts) = t {
                for p in parts {
                    if let StrPart::Expr(_, offset) = p {
                        *offset = 0; // positions move, content must not
                    }
                }
            }
        }
        // Blank lines and the final line end carry no meaning.
        toks.dedup_by(|a, b| *a == Tok::Newline && *b == Tok::Newline);
        if toks.first() == Some(&Tok::Newline) {
            toks.remove(0);
        }
        if toks.len() >= 2 && toks[toks.len() - 2] == Tok::Newline {
            toks.remove(toks.len() - 2);
        }
        toks
    };
    if kinds(src) != kinds(&out) {
        return Err("internal error: formatting would change the program; file left untouched".to_string());
    }
    Ok(out)
}
