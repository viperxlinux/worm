//! Lexer. Statements end at a newline; there are no semicolons.
//! A newline is NOT a statement end when it is inside `()` or `[]`, follows a
//! token that cannot end a statement (an operator, `,`, `=`, ...), or precedes
//! `.`, `else`, `requires`, `ensures` or `{`.

use crate::diag::{Diag, Span};

#[derive(Clone, Debug, PartialEq)]
pub enum StrPart {
    Lit(String),
    /// Source text of an interpolated expression and its absolute offset.
    Expr(String, usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Int(i64),
    /// 9223372036854775808: only valid directly after a unary minus.
    IntMin,
    Float(f64),
    Str(Vec<StrPart>),
    Ident(String),
    TypeIdent(String),
    Fn,
    Let,
    Var,
    If,
    Else,
    Match,
    For,
    In,
    While,
    Return,
    Break,
    Continue,
    Struct,
    Enum,
    Test,
    Assert,
    Requires,
    Ensures,
    Import,
    True,
    False,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Dot,
    Arrow,
    FatArrow,
    Eq,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    AndAnd,
    OrOr,
    Question,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    Newline,
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

fn symbol(t: &Tok) -> &'static str {
    match t {
        Tok::Fn => "fn",
        Tok::Let => "let",
        Tok::Var => "var",
        Tok::If => "if",
        Tok::Else => "else",
        Tok::Match => "match",
        Tok::For => "for",
        Tok::In => "in",
        Tok::While => "while",
        Tok::Return => "return",
        Tok::Break => "break",
        Tok::Continue => "continue",
        Tok::Struct => "struct",
        Tok::Enum => "enum",
        Tok::Test => "test",
        Tok::Assert => "assert",
        Tok::Requires => "requires",
        Tok::Ensures => "ensures",
        Tok::Import => "import",
        Tok::True => "true",
        Tok::False => "false",
        Tok::LParen => "(",
        Tok::RParen => ")",
        Tok::LBrace => "{",
        Tok::RBrace => "}",
        Tok::LBracket => "[",
        Tok::RBracket => "]",
        Tok::Comma => ",",
        Tok::Colon => ":",
        Tok::Dot => ".",
        Tok::Arrow => "->",
        Tok::FatArrow => "=>",
        Tok::Eq => "=",
        Tok::EqEq => "==",
        Tok::NotEq => "!=",
        Tok::Lt => "<",
        Tok::Le => "<=",
        Tok::Gt => ">",
        Tok::Ge => ">=",
        Tok::Plus => "+",
        Tok::Minus => "-",
        Tok::Star => "*",
        Tok::Slash => "/",
        Tok::Percent => "%",
        Tok::Bang => "!",
        Tok::AndAnd => "&&",
        Tok::OrOr => "||",
        Tok::Question => "?",
        Tok::PlusEq => "+=",
        Tok::MinusEq => "-=",
        Tok::StarEq => "*=",
        Tok::SlashEq => "/=",
        _ => "?",
    }
}

pub fn describe(t: &Tok) -> String {
    match t {
        Tok::Int(_) | Tok::IntMin | Tok::Float(_) => "a number".into(),
        Tok::Str(_) => "a string".into(),
        Tok::Ident(s) | Tok::TypeIdent(s) => format!("`{s}`"),
        Tok::Newline => "end of line".into(),
        Tok::Eof => "end of file".into(),
        other => format!("`{}`", symbol(other)),
    }
}

fn keyword(s: &str) -> Option<Tok> {
    Some(match s {
        "fn" => Tok::Fn,
        "let" => Tok::Let,
        "var" => Tok::Var,
        "if" => Tok::If,
        "else" => Tok::Else,
        "match" => Tok::Match,
        "for" => Tok::For,
        "in" => Tok::In,
        "while" => Tok::While,
        "return" => Tok::Return,
        "break" => Tok::Break,
        "continue" => Tok::Continue,
        "struct" => Tok::Struct,
        "enum" => Tok::Enum,
        "test" => Tok::Test,
        "assert" => Tok::Assert,
        "requires" => Tok::Requires,
        "ensures" => Tok::Ensures,
        "import" => Tok::Import,
        "true" => Tok::True,
        "false" => Tok::False,
        _ => return None,
    })
}

/// Tokens after which a newline never ends a statement.
fn continues_line(t: &Tok) -> bool {
    matches!(
        t,
        Tok::LParen
            | Tok::LBracket
            | Tok::LBrace
            | Tok::Comma
            | Tok::Colon
            | Tok::Dot
            | Tok::Arrow
            | Tok::FatArrow
            | Tok::Eq
            | Tok::EqEq
            | Tok::NotEq
            | Tok::Lt
            | Tok::Le
            | Tok::Gt
            | Tok::Ge
            | Tok::Plus
            | Tok::Minus
            | Tok::Star
            | Tok::Slash
            | Tok::Percent
            | Tok::AndAnd
            | Tok::OrOr
            | Tok::PlusEq
            | Tok::MinusEq
            | Tok::StarEq
            | Tok::SlashEq
            | Tok::Else
            | Tok::In
    )
}

fn err(start: usize, end: usize, msg: impl Into<String>) -> Diag {
    Diag::new("E0001", Span::new(start, end), msg)
}

/// Lex `src`; `base` is added to every span (used for string interpolation).
/// Lexical errors go to `errs` and lexing continues past them, so one stray
/// character does not hide every other problem in the file.
pub fn lex(src: &str, base: usize, errs: &mut Vec<Diag>) -> Vec<Token> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut raw: Vec<Token> = Vec::new();
    let mut stack: Vec<u8> = Vec::new();
    let push = |raw: &mut Vec<Token>, tok: Tok, s: usize, e: usize| {
        raw.push(Token { tok, span: Span::new(base + s, base + e) })
    };

    while i < b.len() {
        let c = b[i];
        let next = if i + 1 < b.len() { b[i + 1] } else { 0 };
        match c {
            b' ' | b'\t' | b'\r' => i += 1,
            // A byte-order mark at the start of a file is not content.
            0xEF if b[i..].starts_with(&[0xEF, 0xBB, 0xBF]) => i += 3,
            b'\n' => {
                if !matches!(stack.last(), Some(b'(') | Some(b'[')) {
                    push(&mut raw, Tok::Newline, i, i + 1);
                }
                i += 1;
            }
            b'/' if next == b'/' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'0'..=b'9' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') {
                    i += 1;
                }
                let mut is_float = false;
                if i + 1 < b.len() && b[i] == b'.' && b[i + 1].is_ascii_digit() {
                    is_float = true;
                    i += 1;
                    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') {
                        i += 1;
                    }
                }
                // Exponent: 1e9, 2.5e-3
                if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
                    let mut j = i + 1;
                    if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
                        j += 1;
                    }
                    if j < b.len() && b[j].is_ascii_digit() {
                        is_float = true;
                        while j < b.len() && b[j].is_ascii_digit() {
                            j += 1;
                        }
                        i = j;
                    }
                }
                let text: String = src[s..i].chars().filter(|c| *c != '_').collect();
                if is_float {
                    let v: f64 = text.parse().unwrap_or_else(|_| {
                        errs.push(err(base + s, base + i, "invalid float literal"));
                        0.0
                    });
                    push(&mut raw, Tok::Float(v), s, i);
                } else {
                    if text == "9223372036854775808" {
                        push(&mut raw, Tok::IntMin, s, i);
                        continue;
                    }
                    let v: i64 = text.parse().unwrap_or_else(|_| {
                        errs.push(err(base + s, base + i, "integer literal does not fit in Int (64-bit signed)"));
                        0
                    });
                    push(&mut raw, Tok::Int(v), s, i);
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let text = &src[s..i];
                let tok = match keyword(text) {
                    Some(k) => k,
                    None if c.is_ascii_uppercase() => Tok::TypeIdent(text.to_string()),
                    None => Tok::Ident(text.to_string()),
                };
                push(&mut raw, tok, s, i);
            }
            b'"' => {
                match lex_string(src, i, base) {
                    Ok((parts, end)) => {
                        push(&mut raw, Tok::Str(parts), i, end);
                        i = end;
                    }
                    Err(d) => {
                        // Give up on the rest of this line and carry on.
                        errs.push(d);
                        let end = (i..b.len()).find(|&j| b[j] == b'\n').unwrap_or(b.len());
                        push(&mut raw, Tok::Str(vec![StrPart::Lit(String::new())]), i, end);
                        i = end;
                    }
                }
            }
            _ => {
                let two = |a: u8, bb: u8| c == a && next == bb;
                let (tok, len) = if two(b'-', b'>') {
                    (Tok::Arrow, 2)
                } else if two(b'=', b'>') {
                    (Tok::FatArrow, 2)
                } else if two(b'=', b'=') {
                    (Tok::EqEq, 2)
                } else if two(b'!', b'=') {
                    (Tok::NotEq, 2)
                } else if two(b'<', b'=') {
                    (Tok::Le, 2)
                } else if two(b'>', b'=') {
                    (Tok::Ge, 2)
                } else if two(b'&', b'&') {
                    (Tok::AndAnd, 2)
                } else if two(b'|', b'|') {
                    (Tok::OrOr, 2)
                } else if two(b'+', b'=') {
                    (Tok::PlusEq, 2)
                } else if two(b'-', b'=') {
                    (Tok::MinusEq, 2)
                } else if two(b'*', b'=') {
                    (Tok::StarEq, 2)
                } else if two(b'/', b'=') {
                    (Tok::SlashEq, 2)
                } else {
                    let t = match c {
                        b'(' => Tok::LParen,
                        b')' => Tok::RParen,
                        b'{' => Tok::LBrace,
                        b'}' => Tok::RBrace,
                        b'[' => Tok::LBracket,
                        b']' => Tok::RBracket,
                        b',' => Tok::Comma,
                        b':' if next == b':' => {
                            let mut d = err(base + i, base + i + 2, "Worm has no `::` paths")
                                .help("enum variants and functions are used by their bare name: `Circle(2.0)`, not `Shape::Circle(2.0)`");
                            if let Some(prev) = raw.last() {
                                if matches!(prev.tok, Tok::TypeIdent(_)) && prev.span.end == base + i {
                                    d = d.fix(Span::new(prev.span.start, base + i + 2), "");
                                    raw.pop(); // continue as if the fix were applied
                                }
                            }
                            errs.push(d);
                            i += 2;
                            continue;
                        }
                        b':' => Tok::Colon,
                        b'.' => Tok::Dot,
                        b'=' => Tok::Eq,
                        b'<' => Tok::Lt,
                        b'>' => Tok::Gt,
                        b'+' => Tok::Plus,
                        b'-' => Tok::Minus,
                        b'*' => Tok::Star,
                        b'/' => Tok::Slash,
                        b'%' => Tok::Percent,
                        b'!' => Tok::Bang,
                        b'?' => Tok::Question,
                        b';' => {
                            errs.push(
                                {
                                    let d = err(base + i, base + i + 1, "Worm has no semicolons")
                                        .label("remove this")
                                        .help("statements end at the end of the line; write one statement per line");
                                    // At the end of a line the `;` just goes; between two
                                    // statements it becomes the line break it stands for.
                                    let line_start = src[..i].rfind('\n').map_or(0, |j| j + 1);
                                    let line_end = (i..b.len()).find(|&j| b[j] == b'\n').unwrap_or(b.len());
                                    let after = src[i + 1..line_end].trim();
                                    if after.is_empty() || after.starts_with("//") || after.starts_with('}') {
                                        d.fix(Span::new(base + i, base + i + 1), "")
                                    } else {
                                        let indent: String = src[line_start..i].chars().take_while(|c| c.is_whitespace()).collect();
                                        let skip = src[i + 1..line_end].len() - src[i + 1..line_end].trim_start().len();
                                        d.fix(Span::new(base + i, base + i + 1 + skip), format!("\n{indent}"))
                                    }
                                },
                            );
                            i += 1;
                            continue;
                        }
                        b'`' => {
                            // Raw string: no escapes, no interpolation, one line.
                            match (i + 1..b.len()).find(|&j| b[j] == b'`' || b[j] == b'\n') {
                                Some(j) if b[j] == b'`' => {
                                    push(&mut raw, Tok::Str(vec![StrPart::Lit(src[i + 1..j].to_string())]), i, j + 1);
                                    i = j + 1;
                                }
                                other => {
                                    let end = other.unwrap_or(b.len());
                                    errs.push(
                                        err(base + i, base + end, "unterminated raw string")
                                            .help("a raw string runs from one backtick to the next on the same line: `{\"a\": 1}`"),
                                    );
                                    push(&mut raw, Tok::Str(vec![StrPart::Lit(String::new())]), i, end);
                                    i = end;
                                }
                            }
                            continue;
                        }
                        b'\'' => {
                            let mut d = err(base + i, base + i + 1, "Worm has no character type or single-quoted strings")
                                .help("use a double-quoted Str: \"a\"; see `chars`, `ord`, `chr`, `is_digit`, `is_alpha`");
                            // 'a' -> "a": recover as the string the author meant.
                            let close = (i + 1..b.len()).find(|&j| b[j] == b'\'' || b[j] == b'\n');
                            match close {
                                // Only a clean `'text'` with no other quote on the line is
                                // rewritten; anything else needs a human decision.
                                Some(j) if b[j] == b'\''
                                    && !src[i + 1..j].contains(['"', '\\', '{', '}'])
                                    && {
                                        let ls = src[..i].rfind('\n').map_or(0, |k| k + 1);
                                        let le = (i..b.len()).find(|&k| b[k] == b'\n').unwrap_or(b.len());
                                        src[ls..le].matches('\'').count() == 2
                                    } =>
                                {
                                    let text = src[i + 1..j].to_string();
                                    d = d.fix(Span::new(base + i, base + j + 1), format!("\"{text}\""));
                                    errs.push(d);
                                    push(&mut raw, Tok::Str(vec![StrPart::Lit(text)]), i, j + 1);
                                    i = j + 1;
                                }
                                _ => {
                                    errs.push(d);
                                    i += 1;
                                }
                            }
                            continue;
                        }
                        _ => {
                            let ch = src[i..].chars().next().unwrap();
                            let mut d = err(base + i, base + i + ch.len_utf8(), if ch.is_control() {
                                format!("unexpected control character U+{:04X}", ch as u32)
                            } else {
                                format!("unexpected character `{ch}`")
                            });
                            if ch == '|' {
                                d = d.help("lambdas are written `fn(x) => x + 1`; logical or is `||`; a `match` takes one pattern per arm (use a guard: `x if x == 1 || x == 2 => ...`)");
                                // `|x|` has two bars: report the pair once.
                                let line_start = src[..i].rfind('\n').map_or(0, |j| j + 1);
                                if errs.last().is_some_and(|p| p.span.start >= base + line_start && p.message == d.message) {
                                    i += 1;
                                    continue;
                                }
                            } else if ch == '&' {
                                d = d.help("Worm has no references; logical and is `&&`");
                            }
                            errs.push(d);
                            i += ch.len_utf8();
                            continue;
                        }
                    };
                    (t, 1)
                };
                match c {
                    b'(' | b'[' | b'{' => stack.push(c),
                    b')' | b']' | b'}' => {
                        stack.pop();
                    }
                    _ => {}
                }
                push(&mut raw, tok, i, i + len);
                i += len;
            }
        }
    }
    push(&mut raw, Tok::Eof, b.len(), b.len());

    // Drop newlines that do not end a statement.
    let mut out: Vec<Token> = Vec::with_capacity(raw.len());
    for idx in 0..raw.len() {
        if raw[idx].tok == Tok::Newline {
            let next = &raw[idx + 1].tok;
            let drop_before = matches!(
                next,
                Tok::Newline | Tok::Dot | Tok::Else | Tok::Requires | Tok::Ensures | Tok::LBrace
            );
            let drop_after = match out.last() {
                None => true,
                Some(p) => continues_line(&p.tok),
            };
            if drop_before || drop_after {
                continue;
            }
        }
        out.push(raw[idx].clone());
    }
    out
}

/// `b[start]` is an opening quote; returns the index just past the closing
/// quote, skipping escapes and nested `{...}` interpolations.
pub fn skip_string(b: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    let mut depth = 0usize;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'\n' => return None,
            b'"' if depth == 0 => return Some(i + 1),
            b'"' => {
                i = skip_string(b, i)?;
                continue;
            }
            // A raw string inside an interpolation: nothing in it counts.
            b'`' if depth > 0 => i = (i + 1..b.len()).find(|&k| b[k] == b'`')?,
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    None
}

fn lex_string(src: &str, start: usize, base: usize) -> Result<(Vec<StrPart>, usize), Diag> {
    let b = src.as_bytes();
    let mut i = start + 1;
    let mut cur: Vec<u8> = Vec::new();
    let mut parts: Vec<StrPart> = Vec::new();
    let unterminated = |at: usize| {
        err(base + start, base + at, "unterminated string literal")
            .help("strings must close with `\"` on the same line; use `\\n` for a line break")
    };
    loop {
        if i >= b.len() {
            return Err(unterminated(i));
        }
        match b[i] {
            b'"' => {
                i += 1;
                break;
            }
            b'\n' => return Err(unterminated(i)),
            b'\\' => {
                let e = if i + 1 < b.len() { b[i + 1] } else { 0 };
                let ch = match e {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    b'0' => 0,
                    b'\\' | b'"' | b'{' | b'}' => e,
                    b'u' if i + 2 < b.len() && b[i + 2] == b'{' => {
                        // \u{1F600}
                        let close = (i + 3..b.len()).find(|&j| b[j] == b'}' || b[j] == b'"' || b[j] == b'\n');
                        let code = close
                            .filter(|&j| b[j] == b'}')
                            .and_then(|j| u32::from_str_radix(&src[i + 3..j], 16).ok())
                            .and_then(char::from_u32);
                        match (code, close) {
                            (Some(c), Some(j)) => {
                                let mut buf = [0u8; 4];
                                cur.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                                i = j + 1;
                                continue;
                            }
                            _ => {
                                return Err(err(base + i, base + i + 3, "invalid unicode escape")
                                    .help("write `\\u{...}` with a hexadecimal code point, e.g. `\\u{41}` for A"));
                            }
                        }
                    }
                    _ => {
                        return Err(err(base + i, base + i + 2, "unknown escape sequence")
                            .help("valid escapes: \\n \\t \\r \\0 \\\\ \\\" \\{ \\} \\u{41}"));
                    }
                };
                cur.push(ch);
                i += 2;
            }
            b'{' => {
                if !cur.is_empty() {
                    parts.push(StrPart::Lit(String::from_utf8(std::mem::take(&mut cur)).unwrap()));
                }
                let mut depth = 1;
                let mut j = i + 1;
                while j < b.len() && depth > 0 {
                    match b[j] {
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        b'"' => match skip_string(b, j) {
                            Some(end) => {
                                j = end;
                                continue;
                            }
                            None => return Err(unterminated(j)),
                        },
                        b'`' => match (j + 1..b.len()).find(|&k| b[k] == b'`') {
                            Some(end) => {
                                j = end + 1;
                                continue;
                            }
                            None => return Err(unterminated(j)),
                        },
                        b'\n' => {
                            return Err(err(base + i, base + j + 1, "string interpolation `{...}` is not closed")
                                .help("close it with `}`, or write `\\{` for a literal brace"));
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if depth > 0 {
                    return Err(unterminated(j));
                }
                parts.push(StrPart::Expr(src[i + 1..j - 1].to_string(), base + i + 1));
                i = j;
            }
            // A `}` with no `{` before it can only be the character itself.
            c => {
                cur.push(c);
                i += 1;
            }
        }
    }
    if !cur.is_empty() || parts.is_empty() {
        parts.push(StrPart::Lit(String::from_utf8(cur).unwrap()));
    }
    Ok((parts, i))
}
