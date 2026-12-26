use crate::ast::*;
use crate::diag::{Diag, Span};
use crate::lexer::{describe, lex, StrPart, Tok, Token};

type PResult<T> = Result<T, Diag>;

pub struct Parser {
    toks: Vec<Token>,
    pos: usize,
    last_end: usize,
    /// For each token: does it start at column 0? (used for error recovery)
    col0: Vec<bool>,
    /// Identifiers seen while inside a lambda body (for closure capture).
    names: Vec<String>,
    lambda_depth: usize,
    /// Errors inside function bodies, recovered without losing the item.
    soft: Vec<Diag>,
    /// Names of this file's `private fn`s. Inside the file every use of such
    /// a name is rewritten to a name no other file can spell.
    private: Vec<String>,
    /// Private struct, enum and variant names of this file (untagged).
    private_types: Vec<String>,
    file_tag: usize,
    nest: usize,
    line_start: Vec<bool>,
}

const MAX_NEST: usize = 256;

/// Names agents commonly reach for from other languages.
pub fn type_alias_hint(name: &str) -> Option<&'static str> {
    Some(match name {
        "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "isize" | "usize" | "int"
        | "Integer" | "Number" | "number" | "I64" | "I32" => "Int",
        "f32" | "f64" | "float" | "double" | "Double" | "F64" => "Float",
        "bool" | "boolean" | "Boolean" => "Bool",
        "String" | "string" | "str" | "char" | "Char" => "Str",
        "Vec" | "Array" | "list" | "Slice" => "List",
        "void" | "Void" | "None" | "Nil" => "Unit",
        "Maybe" | "Optional" => "Option",
        "HashMap" | "BTreeMap" | "Dict" | "dict" | "Dictionary" | "Record" | "Object" => "Map",
        "Func" | "Function" | "Callable" | "Closure" => "Fn",
        _ => return None,
    })
}

/// Parse one file. `base` is the file's offset in the combined source of
/// the whole program; every span is shifted by it.
///
/// The flag is true when the program is too damaged to type-check: a
/// declaration is missing, or the lexer had to guess. A syntax error inside a
/// function body is not fatal: the signature survives, so the rest of the
/// program is still checked and all errors arrive in one round.
const BUILTIN_TYPE_NAMES: &[&str] =
    &["Int", "Float", "Bool", "Str", "Unit", "List", "Option", "Result", "Map", "Fn", "Some", "None", "Ok", "Err"];

/// Names declared by `private struct Name` and `private enum Name { A, B }`
/// (the enum's variants are private with it).
fn private_type_names(toks: &[Token]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < toks.len() {
        let is_private = matches!(&toks[i].tok, Tok::Ident(w) if w == "private");
        match (&toks[i + 1].tok, &toks[i + 2].tok) {
            // A built-in name is reported as such, and keeps its meaning.
            (Tok::Struct | Tok::Enum, Tok::TypeIdent(n)) if is_private && BUILTIN_TYPE_NAMES.contains(&n.as_str()) => {}
            (Tok::Struct, Tok::TypeIdent(n)) if is_private => out.push(n.clone()),
            (Tok::Enum, Tok::TypeIdent(n)) if is_private => {
                out.push(n.clone());
                let mut j = i + 3;
                while j < toks.len() && !matches!(toks[j].tok, Tok::LBrace | Tok::Newline | Tok::Eof) {
                    j += 1;
                }
                if j < toks.len() && toks[j].tok == Tok::LBrace {
                    let mut depth = 0usize;
                    let mut k = j + 1;
                    while k < toks.len() {
                        match &toks[k].tok {
                            Tok::RBrace if depth == 0 => break,
                            Tok::Eof => break,
                            Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                            Tok::RParen | Tok::RBracket | Tok::RBrace => depth = depth.saturating_sub(1),
                            Tok::TypeIdent(v)
                                if depth == 0
                                    && matches!(toks[k - 1].tok, Tok::LBrace | Tok::Comma | Tok::Newline)
                                    && !BUILTIN_TYPE_NAMES.contains(&v.as_str()) =>
                            {
                                out.push(v.clone())
                            }
                            _ => {}
                        }
                        k += 1;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Private type and variant names become file-specific names everywhere
/// they are written in the file.
fn tag_types(toks: &mut [Token], private: &[String], file_tag: usize) {
    if private.is_empty() {
        return;
    }
    for t in toks {
        if let Tok::TypeIdent(n) = &mut t.tok {
            if private.contains(n) {
                *n = format!("{n}{}{file_tag}", crate::diag::PRIVATE_MARK);
            }
        }
    }
}

pub fn parse(src: &str, base: usize) -> (Program, Vec<Diag>, bool) {
    let mut diags = Vec::new();
    let toks = lex(src, base, &mut diags);
    // Places where the lexer had to guess. One inside a function or test
    // spoils only that body; anywhere else, the whole file.
    let lex_bad: Vec<usize> = diags.iter().filter(|d| !d.fix.as_ref().is_some_and(|f| f.safe)).map(|d| d.span.start).collect();
    let mut lex_seen = 0;
    let mut fatal = false;
    let b = src.as_bytes();
    let col0: Vec<bool> = toks
        .iter()
        .map(|t| t.span.start == base || b.get(t.span.start - base - 1) == Some(&b'\n'))
        .collect();
    // First token on its line, however far it is indented.
    let line_start: Vec<bool> = toks
        .iter()
        .map(|t| {
            let at = t.span.start - base;
            b[..at].iter().rev().take_while(|c| **c != b'\n').all(|c| *c == b' ' || *c == b'\t' || *c == b'\r')
        })
        .collect();
    // `private fn name`: collected first, so that uses before the definition
    // are recognised too.
    let private: Vec<String> = toks
        .windows(3)
        .filter_map(|w| match (&w[0].tok, &w[1].tok, &w[2].tok) {
            (Tok::Ident(kw), Tok::Fn, Tok::Ident(name)) if kw == "private" => Some(name.clone()),
            (Tok::Ident(kw), Tok::Ident(c), Tok::Ident(name)) if kw == "private" && c == "const" => Some(name.clone()),
            _ => None,
        })
        .collect();
    let private_types = private_type_names(&toks);
    let mut toks = toks;
    tag_types(&mut toks, &private_types, base);
    let mut p = Parser { toks, pos: 0, last_end: 0, col0, names: vec![], lambda_depth: 0, soft: vec![], private, private_types, file_tag: base, nest: 0, line_start };
    let mut items = Vec::new();
    loop {
        p.skip_newlines();
        if *p.peek() == Tok::Eof {
            break;
        }
        if *p.peek() == Tok::RBrace {
            // A stray `}` between items costs one message, not the type check.
            diags.push(Diag::new("E0002", p.span(), "this `}` closes nothing").label("remove it").help("every `{` before it is already closed"));
            p.pos += 1;
            continue;
        }
        let from = p.span().start;
        let parsed = p.parse_item();
        let to = if p.pos > 0 { p.toks[p.pos - 1].span.end } else { from };
        let hit = lex_bad.iter().filter(|&&at| at >= from && at < to.max(from + 1)).count();
        lex_seen += hit;
        // A lexical error before the body opens damages the declaration itself.
        let body_at = p.toks.iter().find(|t| t.span.start >= from && t.tok == Tok::LBrace).map_or(usize::MAX, |t| t.span.start);
        if lex_bad.iter().any(|&at| at >= from && at < to.max(from + 1) && at < body_at) {
            fatal = true;
        }
        match parsed {
            Ok(mut it) => {
                if hit > 0 {
                    // The lexical error is already reported; what the parser
                    // made of the damaged body would only be noise.
                    p.soft.clear();
                    match &mut it {
                        Item::Fn(f) => {
                            f.broken = true;
                            f.requires.clear();
                            f.ensures.clear();
                            f.body = Block { stmts: vec![], span: f.name_span };
                        }
                        Item::Test(t) => t.body.stmts.clear(),
                        _ => fatal = true,
                    }
                }
                items.push(it)
            }
            Err(d) => {
                diags.push(d);
                fatal = true;
                p.recover();
            }
        }
        diags.append(&mut p.soft);
    }
    if lex_seen < lex_bad.len() {
        fatal = true;
    }
    (Program { items }, diags, fatal)
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn peek2(&self) -> &Tok {
        &self.toks[(self.pos + 1).min(self.toks.len() - 1)].tok
    }
    fn span(&self) -> Span {
        self.toks[self.pos].span
    }
    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        self.last_end = t.span.end;
        t
    }
    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == t {
            self.bump();
            true
        } else {
            false
        }
    }
    fn skip_newlines(&mut self) {
        while *self.peek() == Tok::Newline {
            self.bump();
        }
    }
    fn err_expected(&self, what: &str) -> Diag {
        Diag::new(
            "E0002",
            self.span(),
            format!("expected {what}, found {}", describe(self.peek())),
        )
        .label("unexpected here")
    }
    fn expect(&mut self, t: Tok, what: &str) -> PResult<Span> {
        if *self.peek() == t {
            Ok(self.bump().span)
        } else {
            Err(self.err_expected(what))
        }
    }
    fn ident(&mut self, what: &str) -> PResult<(String, Span)> {
        match self.peek().clone() {
            Tok::Ident(s) => Ok((s, self.bump().span)),
            Tok::TypeIdent(s) => Err(Diag::new(
                "E0002",
                self.span(),
                format!("{what} must start with a lowercase letter, found `{s}`"),
            )
            .help("capitalised names are reserved for types and enum variants")),
            Tok::Fn | Tok::Let | Tok::Var | Tok::If | Tok::Else | Tok::Match | Tok::For | Tok::In | Tok::While
            | Tok::Return | Tok::Break | Tok::Continue | Tok::Struct | Tok::Enum | Tok::Test | Tok::Assert
            | Tok::Requires | Tok::Ensures | Tok::Import | Tok::True | Tok::False => {
                let word = describe(self.peek());
                Err(Diag::new("E0002", self.span(), format!("expected {what}, but {word} is a reserved word"))
                    .help("choose a different name, for example by adding a suffix"))
            }
            _ => Err(self.err_expected(what)),
        }
    }
    fn type_ident(&mut self, what: &str) -> PResult<(String, Span)> {
        match self.peek().clone() {
            Tok::TypeIdent(s) => Ok((s, self.bump().span)),
            Tok::Ident(s) => {
                let mut d = Diag::new(
                    "E0002",
                    self.span(),
                    format!("{what} must start with an uppercase letter, found `{s}`"),
                );
                if let Some(alias) = type_alias_hint(&s) {
                    d = d.help(format!("the Worm type is `{alias}`")).fix(self.span(), alias);
                }
                Err(d)
            }
            _ => Err(self.err_expected(what)),
        }
    }

    /// Skip to the next token that starts a line at column 0 (top-level
    /// items are never indented), so one bad item costs one diagnostic.
    fn recover(&mut self) {
        if *self.peek() != Tok::Eof {
            self.pos += 1;
        }
        while *self.peek() != Tok::Eof {
            // A `{` or `}` in column 0 belongs to the item being skipped.
            let top = self.col0[self.pos] && !matches!(self.peek(), Tok::RBrace | Tok::LBrace | Tok::Newline);
            if top || self.starts_item(self.pos) {
                break;
            }
            self.pos += 1;
        }
    }

    /// Does a declaration begin at token `i`? It must be the first thing on
    /// its line and look like one: `fn name`, `struct Name`, `test "..."`.
    fn starts_item(&self, i: usize) -> bool {
        if self.line_start.get(i) != Some(&true) {
            return false;
        }
        let next = self.toks.get(i + 1).map(|t| &t.tok);
        match &self.toks[i].tok {
            Tok::Fn => matches!(next, Some(Tok::Ident(_))),
            Tok::Struct | Tok::Enum => matches!(next, Some(Tok::TypeIdent(_))),
            Tok::Test | Tok::Import => matches!(next, Some(Tok::Str(_))),
            Tok::Ident(w) if w == "const" => matches!(next, Some(Tok::Ident(_) | Tok::TypeIdent(_))),
            Tok::Ident(w) => w == "private" && (matches!(next, Some(Tok::Fn | Tok::Struct | Tok::Enum)) || matches!(next, Some(Tok::Ident(c)) if c == "const")),
            _ => false,
        }
    }

    /// After a syntax error in the body of the item that began at token
    /// `from`: continue at the next top-level item. Items start in column 0,
    /// so if the parser already ran past one (a missing `}`), go back to it.
    fn resync(&mut self, from: usize) {
        let last = self.pos.min(self.toks.len() - 1);
        if let Some(i) = (from + 1..=last).find(|&i| self.starts_item(i)) {
            self.pos = i;
            return;
        }
        while *self.peek() != Tok::Eof
            && !self.starts_item(self.pos)
            && !(self.col0[self.pos] && !matches!(self.peek(), Tok::RBrace | Tok::LBrace | Tok::Newline))
        {
            self.pos += 1;
        }
    }

    /// The program-wide name of `name` as written in this file.
    fn resolve_name(&self, name: String) -> String {
        if self.private.contains(&name) {
            format!("{name}{}{}", crate::diag::PRIVATE_MARK, self.file_tag)
        } else {
            name
        }
    }

    /// A variable may not reuse the name of one of this file's private
    /// functions: every use of that name means the function.
    fn not_private(&self, name: &str, span: Span) -> PResult<()> {
        if self.private.iter().any(|p| p == name) {
            return Err(Diag::new("E0206", span, format!("`{name}` is a private function or constant of this file; a variable cannot reuse its name"))
                .help("rename the variable"));
        }
        Ok(())
    }

    fn parse_item(&mut self) -> PResult<Item> {
        if matches!(self.peek(), Tok::Ident(w) if w == "private") {
            match self.peek2() {
                Tok::Fn => {
                    self.bump();
                    return self.parse_fn().map(Item::Fn);
                }
                Tok::Struct => {
                    self.bump();
                    return self.parse_struct().map(Item::Struct);
                }
                Tok::Enum => {
                    self.bump();
                    return self.parse_enum().map(Item::Enum);
                }
                Tok::Ident(c) if c == "const" => {
                    self.bump();
                    return self.parse_const().map(Item::Fn);
                }
                _ => {}
            }
            self.bump();
            return Err(self
                .err_expected("`fn`, `const`, `struct` or `enum` after `private`")
                .help("functions, constants, structs and enums can be private to their file; tests and imports cannot"));
        }
        if matches!(self.peek(), Tok::Ident(w) if w == "const") && matches!(self.peek2(), Tok::Ident(_) | Tok::TypeIdent(_)) {
            return self.parse_const().map(Item::Fn);
        }
        match self.peek() {
            Tok::Fn => self.parse_fn().map(Item::Fn),
            Tok::Struct => self.parse_struct().map(Item::Struct),
            Tok::Enum => self.parse_enum().map(Item::Enum),
            Tok::Test => self.parse_test().map(Item::Test),
            Tok::Import => {
                let start = self.bump().span;
                match self.peek().clone() {
                    Tok::Str(parts) if matches!(parts.as_slice(), [StrPart::Lit(_)]) => {
                        let end = self.bump().span;
                        let [StrPart::Lit(path)] = parts.as_slice() else { unreachable!() };
                        Ok(Item::Import(path.clone(), start.to(end)))
                    }
                    _ => Err(self
                        .err_expected("a file path in quotes")
                        .help("write `import \"shapes.worm\"` (path relative to this file)")),
                }
            }
            _ => Err(self
                .err_expected("`fn`, `const`, `struct`, `enum`, `test` or `import` at top level")
                .help("statements must live inside a function, e.g. `fn main() ! io { ... }`; a value shared by the whole file is a constant: `const limit: Int = 100`")),
        }
    }

    fn parse_type(&mut self) -> PResult<TypeExpr> {
        self.enter()?;
        let r = self.parse_type_inner();
        self.nest -= 1;
        r
    }

    fn parse_type_inner(&mut self) -> PResult<TypeExpr> {
        if *self.peek() == Tok::LParen {
            let start = self.bump().span;
            let mut items = Vec::new();
            while *self.peek() != Tok::RParen {
                items.push(self.parse_type()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            let end = self.expect(Tok::RParen, "`)`")?;
            return Ok(match items.len() {
                0 => TypeExpr { name: "Unit".into(), args: vec![], effects: vec![], span: start.to(end) },
                1 => items.pop().unwrap(),
                _ => TypeExpr { name: "(tuple)".into(), args: items, effects: vec![], span: start.to(end) },
            });
        }
        let (name, span) = self.type_ident("a type name")?;
        let mut args = Vec::new();
        let mut end = span;
        if name == "Fn" && self.eat(&Tok::LParen) {
            while *self.peek() != Tok::RParen {
                args.push(self.parse_type()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            self.expect(Tok::RParen, "`)`")?;
            let ret = if self.eat(&Tok::Arrow) {
                self.parse_type()?
            } else {
                let at = Span::new(self.last_end, self.last_end);
                TypeExpr { name: "Unit".into(), args: vec![], effects: vec![], span: at }
            };
            args.push(ret);
            // `! io, fs` - but a `,` followed by `name:` starts the next parameter.
            let mut effects = Vec::new();
            if self.eat(&Tok::Bang) {
                loop {
                    effects.push(self.ident("an effect name")?);
                    let more = *self.peek() == Tok::Comma
                        && matches!(self.peek2(), Tok::Ident(_))
                        && self.toks.get(self.pos + 2).map_or(true, |t| t.tok != Tok::Colon);
                    if !more {
                        break;
                    }
                    self.bump();
                }
            }
            let full = span.to(Span::new(self.last_end, self.last_end));
            return Ok(TypeExpr { name, args, effects, span: full });
        }
        if self.eat(&Tok::LBracket) {
            loop {
                if *self.peek() == Tok::RBracket {
                    break;
                }
                args.push(self.parse_type()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            end = self.expect(Tok::RBracket, "`]`")?;
        } else if *self.peek() == Tok::Lt {
            return Err(Diag::new("E0002", self.span(), "type arguments use square brackets")
                .help(format!("write `{name}[T]` instead of `{name}<T>`")));
        }
        Ok(TypeExpr { name, args, effects: vec![], span: span.to(end) })
    }

    /// `[T, U]` after a function, struct or enum name.
    fn parse_tparams(&mut self) -> PResult<Vec<(String, Span)>> {
        let mut out = Vec::new();
        if self.eat(&Tok::LBracket) {
            loop {
                out.push(self.type_ident("a type parameter name such as `T`")?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
            self.expect(Tok::RBracket, "`]`")?;
        } else if *self.peek() == Tok::Lt {
            return Err(Diag::new("E0002", self.span(), "type parameters use square brackets")
                .help("write `fn name[T](...)` instead of `fn name<T>(...)`"));
        }
        Ok(out)
    }

    fn parse_effects(&mut self) -> PResult<Vec<(String, Span)>> {
        let mut effects = Vec::new();
        if self.eat(&Tok::Bang) {
            loop {
                effects.push(self.ident("an effect name")?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
        }
        Ok(effects)
    }

    fn parse_fn(&mut self) -> PResult<FnDecl> {
        let item_start = self.pos;
        self.bump();
        let (name, name_span) = self.ident("a function name")?;
        let name = self.resolve_name(name);
        let tparams = self.parse_tparams()?;
        self.expect(Tok::LParen, "`(`")?;
        let mut params = Vec::new();
        while *self.peek() != Tok::RParen {
            let (pname, pspan) = self.ident("a parameter name")?;
            self.not_private(&pname, pspan)?;
            if *self.peek() != Tok::Colon {
                return Err(self
                    .err_expected("`:` and a type")
                    .help(format!("every parameter needs a type: `{pname}: Int`")));
            }
            self.bump();
            let ty = self.parse_type()?;
            params.push(Param { name: pname, span: pspan.to(ty.span), ty });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(Tok::RParen, "`)`")?;
        let mut ret_fn = None;
        let ret = if self.eat(&Tok::Arrow) {
            let bare = *self.peek() != Tok::LParen;
            let t = self.parse_type()?;
            if bare && t.name == "Fn" {
                ret_fn = Some(t.span);
            }
            Some(t)
        } else {
            None
        };
        let effects = self.parse_effects()?;
        let sig_end = self.last_end;
        let rest_start = self.pos;
        let (requires, ensures, body, broken) = match self.parse_fn_rest() {
            Ok((r, e, b)) => (r, e, b, false),
            // The error came before the body opened: the signature itself
            // is in doubt, and callers must not be judged against it.
            Err(d) if !self.toks[rest_start..self.pos.min(self.toks.len())].iter().any(|t| t.tok == Tok::LBrace) => {
                return Err(d);
            }
            Err(d) => {
                // Keep the signature; skip to the next top-level item.
                self.soft.push(d);
                self.resync(item_start);
                (vec![], vec![], Block { stmts: vec![], span: name_span }, true)
            }
        };
        Ok(FnDecl { name, name_span, tparams, params, ret, effects, sig_end, ret_fn, requires, ensures, body, broken, is_const: false })
    }

    /// `const name: Type = value`
    fn parse_const(&mut self) -> PResult<FnDecl> {
        self.bump();
        if let Tok::TypeIdent(n) = self.peek().clone() {
            let lower = n.to_lowercase();
            return Err(Diag::new("E0002", self.span(), format!("a constant's name starts with a lowercase letter, found `{n}`"))
                .label("capitalised names are types and variants")
                .help(format!("write `const {lower}: ... = ...` and use it as `{lower}`")));
        }
        let (name, name_span) = self.ident("a constant name")?;
        let name = self.resolve_name(name);
        let shown = crate::diag::clean(&name);
        if *self.peek() != Tok::Colon {
            return Err(self
                .err_expected("`:` and a type")
                .help(format!("a constant declares its type: `const {shown}: Int = 100`")));
        }
        self.bump();
        let ty = self.parse_type()?;
        let sig_end = self.last_end;
        if *self.peek() != Tok::Eq {
            return Err(self
                .err_expected("`=` and the constant's value")
                .help(format!("a constant always has a value: `const {shown}: {} = ...`", ty.name)));
        }
        self.bump();
        let value = self.parse_expr()?;
        let body = Block { span: value.span, stmts: vec![Stmt::Expr(value)] };
        Ok(FnDecl { name, name_span, tparams: vec![], params: vec![], ret: Some(ty), effects: vec![], sig_end, ret_fn: None, requires: vec![], ensures: vec![], body, broken: false, is_const: true })
    }

    fn parse_fn_rest(&mut self) -> PResult<(Vec<Expr>, Vec<Expr>, Block)> {
        let mut requires = Vec::new();
        let mut ensures = Vec::new();
        loop {
            if self.eat(&Tok::Requires) {
                requires.push(self.parse_expr()?);
            } else if self.eat(&Tok::Ensures) {
                ensures.push(self.parse_expr()?);
            } else {
                break;
            }
        }
        let mut body = self.parse_block()?;
        if ensures.is_empty() {
            // `ensures` clauses read the parameters after the body has run.
            mark_tail_block(&mut body, true);
        }
        Ok((requires, ensures, body))
    }

    fn parse_struct(&mut self) -> PResult<StructDecl> {
        self.bump();
        let (name, span) = self.type_ident("a struct name")?;
        let tparams = self.parse_tparams()?;
        self.expect(Tok::LBrace, "`{`")?;
        let mut fields = Vec::new();
        loop {
            self.skip_newlines();
            if self.eat(&Tok::RBrace) {
                break;
            }
            let (fname, fspan) = self.ident("a field name")?;
            self.expect(Tok::Colon, "`:`")?;
            let ty = self.parse_type()?;
            fields.push((fname, fspan, ty));
            self.eat(&Tok::Comma);
        }
        Ok(StructDecl { name, span, tparams, fields })
    }

    fn parse_enum(&mut self) -> PResult<EnumDecl> {
        self.bump();
        let (name, span) = self.type_ident("an enum name")?;
        let tparams = self.parse_tparams()?;
        self.expect(Tok::LBrace, "`{`")?;
        let mut variants = Vec::new();
        loop {
            self.skip_newlines();
            if self.eat(&Tok::RBrace) {
                break;
            }
            let (vname, vspan) = self.type_ident("a variant name")?;
            let mut fields = Vec::new();
            if self.eat(&Tok::LParen) {
                while *self.peek() != Tok::RParen {
                    fields.push(self.parse_type()?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                self.expect(Tok::RParen, "`)`")?;
            }
            variants.push(VariantDecl { name: vname, span: vspan, fields });
            if !self.eat(&Tok::Comma) && !matches!(self.peek(), Tok::Newline | Tok::RBrace) {
                return Err(self.err_expected("`,` or a new line between variants"));
            }
        }
        Ok(EnumDecl { name, span, tparams, variants })
    }

    fn parse_test(&mut self) -> PResult<TestDecl> {
        let start = self.bump().span;
        let name = match self.peek().clone() {
            Tok::Str(parts) => {
                let span = self.bump().span;
                match parts.as_slice() {
                    [StrPart::Lit(s)] => s.clone(),
                    _ => {
                        return Err(Diag::new("E0002", span, "test names must be plain strings"));
                    }
                }
            }
            _ => return Err(self.err_expected("a test name in quotes, e.g. `test \"adds numbers\" { ... }`")),
        };
        let span = start.to(Span::new(self.last_end, self.last_end));
        let mut fails = None;
        if matches!(self.peek(), Tok::Ident(w) if w == "fails") {
            self.bump();
            match self.peek().clone() {
                Tok::TypeIdent(code) => fails = Some((code, self.bump().span)),
                _ => {
                    return Err(self
                        .err_expected("a runtime error code")
                        .help("write the code the test must stop with, e.g. `test \"rejects zero\" fails R0004 { ... }`"))
                }
            }
        }
        let effects = self.parse_effects()?;
        let sig_end = self.last_end;
        let item_start = self.pos;
        let body = match self.parse_block() {
            Ok(b) => b,
            Err(d) => {
                // Keep the test; the rest of the file is still checked.
                self.soft.push(d);
                self.resync(item_start);
                Block { stmts: vec![], span }
            }
        };
        Ok(TestDecl { name, fails, span, effects, sig_end, body })
    }

    fn parse_block(&mut self) -> PResult<Block> {
        let start = self.expect(Tok::LBrace, "`{`")?;
        let mut stmts = Vec::new();
        loop {
            self.skip_newlines();
            if *self.peek() == Tok::RBrace {
                break;
            }
            if self.col0.get(self.pos) == Some(&true) && self.starts_item(self.pos) {
                return Err(Diag::new("E0002", start, "this `{` is never closed")
                    .label("opened here")
                    .help("add the missing `}` before the next declaration"));
            }
            if *self.peek() == Tok::Eof {
                return Err(Diag::new("E0002", start, "this `{` is never closed").label("opened here"));
            }
            stmts.push(self.parse_stmt()?);
            if !matches!(self.peek(), Tok::Newline | Tok::RBrace) {
                let help = match self.peek() {
                    Tok::LBrace => "a `{ ... }` block cannot stand on its own; it must follow `if`, `else`, `while`, `for`, `match` or `=>`",
                    Tok::Eq => "`=` assigns to a variable, field or element; to compare use `==`",
                    _ => "write one statement per line",
                };
                return Err(self.err_expected("end of line after statement").help(help));
            }
        }
        let end = self.bump().span;
        Ok(Block { stmts, span: start.to(end) })
    }

    fn parse_stmt(&mut self) -> PResult<Stmt> {
        match self.peek() {
            Tok::Let | Tok::Var => {
                let mutable = *self.peek() == Tok::Var;
                let kw_span = self.bump().span;
                if *self.peek() == Tok::LParen {
                    let pat = self.parse_pattern()?;
                    if *self.peek() == Tok::Colon {
                        return Err(Diag::new("E0002", self.span(), "a destructuring `let` cannot have a type annotation")
                            .help("the types come from the value; annotate the value's source instead"));
                    }
                    self.expect(Tok::Eq, "`=`")?;
                    let value = self.parse_expr()?;
                    return Ok(Stmt::LetPat { pat, mutable, value });
                }
                if let Tok::Ident(m) = self.peek() {
                    if m == "mut" {
                        return Err(Diag::new("E0002", self.span(), "Worm has no `let mut`")
                            .help("declare mutable variables with `var name = ...`")
                            .fix(kw_span.to(self.span()), "var"));
                    }
                }
                let (name, name_span) = self.ident("a variable name")?;
                self.not_private(&name, name_span)?;
                let ty = if self.eat(&Tok::Colon) { Some(self.parse_type()?) } else { None };
                self.expect(Tok::Eq, "`=`")?;
                let value = self.parse_expr()?;
                Ok(Stmt::Let { name, name_span, kw_span, mutable, ty, value })
            }
            Tok::Return => {
                let span = self.bump().span;
                let value = if matches!(self.peek(), Tok::Newline | Tok::RBrace) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                Ok(Stmt::Return(value, span))
            }
            Tok::Break => Ok(Stmt::Break(self.bump().span)),
            Tok::Continue => Ok(Stmt::Continue(self.bump().span)),
            Tok::While => {
                self.bump();
                let cond = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::While { cond, body })
            }
            Tok::For => {
                self.bump();
                let pat = self.parse_pattern()?;
                if !matches!(pat.kind, PatKind::Bind(_) | PatKind::Wild | PatKind::Tuple(_)) {
                    return Err(Diag::new("E0002", pat.span, "expected a loop variable")
                        .help("write `for x in list` or `for (i, x) in enumerate(list)`"));
                }
                if *self.peek() != Tok::In {
                    let mut d = self.err_expected("`in`");
                    if matches!(self.peek(), Tok::Eq | Tok::Comma) {
                        d = d.help("loops are `for x in list`, `for i in range(0, n)` or `for (i, x) in enumerate(list)`");
                    }
                    return Err(d);
                }
                self.bump();
                let iter = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::For { pat, iter, body })
            }
            Tok::Assert => {
                let span = self.bump().span;
                let cond = self.parse_expr()?;
                Ok(Stmt::Assert(cond, span))
            }
            _ => {
                let e = self.parse_expr()?;
                let op = match self.peek() {
                    Tok::Eq => Some(None),
                    Tok::PlusEq => Some(Some(BinOp::Add)),
                    Tok::MinusEq => Some(Some(BinOp::Sub)),
                    Tok::StarEq => Some(Some(BinOp::Mul)),
                    Tok::SlashEq => Some(Some(BinOp::Div)),
                    _ => None,
                };
                let Some(op) = op else { return Ok(Stmt::Expr(e)) };
                if !matches!(e.kind, ExprKind::Var(_) | ExprKind::Field(..) | ExprKind::Index(..)) {
                    return Err(Diag::new("E0002", e.span, "cannot assign to this expression")
                        .help("only variables, fields (`a.b`) and list elements (`a[i]`) can be assigned"));
                }
                self.bump();
                let v = self.parse_expr()?;
                let mut value = v;
                if op.is_none() {
                    mark_assign_move(&e, &mut value);
                }
                Ok(Stmt::Assign { target: e, value, op })
            }
        }
    }

    pub fn parse_expr(&mut self) -> PResult<Expr> {
        self.parse_bin(1)
    }

    fn binop(&self) -> Option<(BinOp, u8)> {
        Some(match self.peek() {
            Tok::OrOr => (BinOp::Or, 1),
            Tok::AndAnd => (BinOp::And, 2),
            Tok::EqEq => (BinOp::Eq, 3),
            Tok::NotEq => (BinOp::Ne, 3),
            Tok::Lt => (BinOp::Lt, 4),
            Tok::Le => (BinOp::Le, 4),
            Tok::Gt => (BinOp::Gt, 4),
            Tok::Ge => (BinOp::Ge, 4),
            Tok::Plus => (BinOp::Add, 5),
            Tok::Minus => (BinOp::Sub, 5),
            Tok::Star => (BinOp::Mul, 6),
            Tok::Slash => (BinOp::Div, 6),
            Tok::Percent => (BinOp::Rem, 6),
            _ => return None,
        })
    }

    fn parse_bin(&mut self, min: u8) -> PResult<Expr> {
        let mut lhs = self.parse_unary()?;
        while let Some((op, prec)) = self.binop() {
            if prec < min {
                break;
            }
            self.bump();
            let rhs = self.parse_bin(prec + 1)?;
            lhs = Expr {
                span: lhs.span.to(rhs.span),
                kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)),
            };
        }
        Ok(lhs)
    }

    /// One more level of nesting; refuses absurd depths, which no reader
    /// (and no later compiler pass) handles well.
    fn enter(&mut self) -> PResult<()> {
        self.nest += 1;
        if self.nest > MAX_NEST {
            return Err(Diag::new("E0002", self.span(), format!("nested more than {MAX_NEST} levels deep"))
                .help("give the inner parts names with `let`, or move them into functions"));
        }
        Ok(())
    }

    fn parse_unary(&mut self) -> PResult<Expr> {
        self.enter()?;
        let r = self.parse_unary_inner();
        self.nest -= 1;
        r
    }

    fn parse_unary_inner(&mut self) -> PResult<Expr> {
        let op = match self.peek() {
            Tok::Minus => UnOp::Neg,
            Tok::Bang => UnOp::Not,
            _ => return self.parse_postfix(),
        };
        let start = self.bump().span;
        if op == UnOp::Neg && *self.peek() == Tok::IntMin {
            let end = self.bump().span;
            return Ok(Expr { span: start.to(end), kind: ExprKind::Int(i64::MIN) });
        }
        let inner = self.parse_unary()?;
        Ok(Expr { span: start.to(inner.span), kind: ExprKind::Unary(op, Box::new(inner)) })
    }

    fn parse_args(&mut self) -> PResult<Vec<Arg>> {
        // `(` already consumed
        let mut args = Vec::new();
        while *self.peek() != Tok::RParen {
            if *self.peek() == Tok::Dot && *self.peek2() == Tok::Dot {
                return Err(Diag::new("E0002", self.span(), "the `..base` of a struct update comes first")
                    .help("write `Point(..old, x: 5)`: the value to copy from, then the fields that change"));
            }
            let name = match (self.peek().clone(), self.peek2()) {
                (Tok::Ident(n), Tok::Colon) => {
                    let sp = self.bump().span;
                    self.bump();
                    Some((n, sp))
                }
                _ => None,
            };
            let value = self.parse_expr()?;
            args.push(Arg { name, value });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(Tok::RParen, "`)` or `,`")?;
        Ok(args)
    }

    fn parse_postfix(&mut self) -> PResult<Expr> {
        let mut e = self.parse_primary()?;
        loop {
            match self.peek() {
                Tok::Dot => {
                    self.bump();
                    if matches!(self.peek(), Tok::Int(_) | Tok::Float(_)) {
                        return Err(Diag::new("E0002", self.span(), "tuple parts have no numbers")
                            .help("take the tuple apart instead: `let (a, b) = pair`"));
                    }
                    let (name, name_span) = self.ident("a field or function name after `.`")?;
                    let name = if *self.peek() == Tok::LParen { self.resolve_name(name) } else { name };
                    if *self.peek() == Tok::LParen && self.lambda_depth > 0 {
                        // `x.f()` may call a local function value `f`: a lambda must capture it.
                        self.names.push(name.clone());
                    }
                    if self.eat(&Tok::LParen) {
                        let mut args = vec![Arg { name: None, value: e.clone() }];
                        args.extend(self.parse_args()?);
                        let span = e.span.to(Span::new(self.last_end, self.last_end));
                        e = Expr { span, kind: ExprKind::Call { name, name_span, args, method: true } };
                    } else {
                        e = Expr {
                            span: e.span.to(name_span),
                            kind: ExprKind::Field(Box::new(e), name, name_span),
                        };
                    }
                }
                Tok::LBracket => {
                    self.bump();
                    let idx = self.parse_expr()?;
                    let end = self.expect(Tok::RBracket, "`]`")?;
                    e = Expr { span: e.span.to(end), kind: ExprKind::Index(Box::new(e), Box::new(idx)) };
                }
                Tok::LParen => {
                    // Calling the value of an expression: `make()(3)`.
                    self.bump();
                    let args = self.parse_args()?;
                    let span = e.span.to(Span::new(self.last_end, self.last_end));
                    e = Expr { span, kind: ExprKind::CallValue(Box::new(e), args) };
                }
                Tok::Question => {
                    let end = self.bump().span;
                    e = Expr { span: e.span.to(end), kind: ExprKind::Try(Box::new(e)) };
                }
                _ => break,
            }
        }
        Ok(e)
    }

    fn parse_primary(&mut self) -> PResult<Expr> {
        let span = self.span();
        match self.peek().clone() {
            Tok::Int(n) => {
                self.bump();
                Ok(Expr { kind: ExprKind::Int(n), span })
            }
            Tok::Float(f) => {
                self.bump();
                Ok(Expr { kind: ExprKind::Float(f), span })
            }
            Tok::True | Tok::False => {
                let b = self.bump().tok == Tok::True;
                Ok(Expr { kind: ExprKind::Bool(b), span })
            }
            Tok::Str(parts) => {
                self.bump();
                let mut segs = Vec::new();
                for p in parts {
                    match p {
                        StrPart::Lit(s) => segs.push(StrSeg::Lit(s)),
                        StrPart::Expr(text, offset) => {
                            if text.trim().is_empty() {
                                return Err(Diag::new(
                                    "E0002",
                                    Span::new(offset.saturating_sub(1), offset + text.len() + 1),
                                    "empty `{}` in a string",
                                )
                                .help("put an expression inside: `\"{name}\"`, or write `\\{\\}` for literal braces"));
                            }
                            let mut errs = Vec::new();
                            let mut toks = lex(&text, offset, &mut errs);
                            if let Some(d) = errs.into_iter().next() {
                                return Err(d);
                            }
                            tag_types(&mut toks, &self.private_types, self.file_tag);
                            let mut sub =
                                Parser {
                                toks,
                                pos: 0,
                                last_end: offset,
                                col0: vec![],
                                names: vec![],
                                lambda_depth: 1,
                                soft: vec![],
                                private: self.private.clone(),
                                private_types: self.private_types.clone(),
                                file_tag: self.file_tag,
                                nest: self.nest,
                                line_start: vec![],
                            };
                            let e = sub.parse_expr().map_err(|mut d| {
                                d.message = d.message.replace("found end of file", "found the end of the `{...}` interpolation");
                                d
                            })?;
                            if self.lambda_depth > 0 {
                                self.names.append(&mut sub.names);
                            }
                            sub.skip_newlines();
                            if *sub.peek() != Tok::Eof {
                                return Err(sub
                                    .err_expected("`}` to close the interpolation")
                                    .help("write `\\{` for a literal brace in a string"));
                            }
                            segs.push(StrSeg::Expr(e));
                        }
                    }
                }
                Ok(Expr { kind: ExprKind::Str(segs), span })
            }
            Tok::Fn => self.parse_lambda(),
            Tok::Ident(name) => {
                self.bump();
                let name = self.resolve_name(name);
                if self.lambda_depth > 0 {
                    self.names.push(name.clone());
                }
                if self.eat(&Tok::LParen) {
                    let args = self.parse_args()?;
                    let full = span.to(Span::new(self.last_end, self.last_end));
                    Ok(Expr { span: full, kind: ExprKind::Call { name, name_span: span, args, method: false } })
                } else {
                    Ok(Expr { kind: ExprKind::Var(name), span })
                }
            }
            Tok::TypeIdent(name) => {
                self.bump();
                if self.eat(&Tok::LParen) {
                    // Struct update: `Point(..old, x: 5)`
                    let base = if *self.peek() == Tok::Dot && *self.peek2() == Tok::Dot {
                        self.bump();
                        self.bump();
                        let b = self.parse_expr()?;
                        if *self.peek() != Tok::RParen {
                            self.expect(Tok::Comma, "`,` or `)`")?;
                        }
                        Some(Box::new(b))
                    } else {
                        None
                    };
                    let args = self.parse_args()?;
                    let full = span.to(Span::new(self.last_end, self.last_end));
                    Ok(Expr { span: full, kind: ExprKind::CtorCall { name, name_span: span, args, base } })
                } else if *self.peek() == Tok::LBrace && matches!(self.peek2(), Tok::Ident(_))
                    && self.toks.get(self.pos + 2).map_or(false, |t| t.tok == Tok::Colon)
                {
                    Err(Diag::new("E0002", self.span(), "struct values are built with parentheses")
                        .help(format!("write `{name}(field: value, ...)` instead of `{name} {{ field: value }}`")))
                } else {
                    Ok(Expr { kind: ExprKind::Ctor(name), span })
                }
            }
            Tok::LParen => {
                self.bump();
                let mut items = Vec::new();
                let mut trailing = false;
                while *self.peek() != Tok::RParen {
                    items.push(self.parse_expr()?);
                    trailing = self.eat(&Tok::Comma);
                    if !trailing {
                        break;
                    }
                }
                let end = self.expect(Tok::RParen, "`)` or `,`")?;
                if items.len() == 1 && trailing {
                    return Err(Diag::new("E0002", span.to(end), "a tuple needs at least two parts")
                        .help("remove the trailing comma: `(value)` is just `value`"));
                }
                if items.len() == 1 && !trailing {
                    // Keep the parentheses in the span so errors underline all of `(a + b)`.
                    let mut inner = items.pop().unwrap();
                    inner.span = span.to(end);
                    return Ok(inner);
                }
                Ok(Expr { kind: ExprKind::Tuple(items), span: span.to(end) })
            }
            Tok::LBracket => {
                self.bump();
                let mut items = Vec::new();
                while *self.peek() != Tok::RBracket {
                    items.push(self.parse_expr()?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                let end = self.expect(Tok::RBracket, "`]` or `,`")?;
                Ok(Expr { kind: ExprKind::List(items), span: span.to(end) })
            }
            Tok::If => self.parse_if(),
            Tok::Match => self.parse_match(),
            Tok::IntMin => Err(Diag::new("E0001", span, "integer literal does not fit in Int (64-bit signed)")),
            Tok::Plus | Tok::Star | Tok::Slash | Tok::Percent | Tok::AndAnd | Tok::OrOr | Tok::EqEq | Tok::NotEq
            | Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge => Err(self
                .err_expected("an expression")
                .help("a line cannot start with a binary operator; end the previous line with it instead")),
            Tok::LBrace => Err(self
                .err_expected("an expression")
                .help("there is no map or struct literal with braces: build a map with `insert(Map(), key, value)` and a struct with `Name(field: value)`")),
            _ => Err(self.err_expected("an expression")),
        }
    }

    fn parse_lambda(&mut self) -> PResult<Expr> {
        let start = self.bump().span;
        if matches!(self.peek(), Tok::Ident(_)) {
            return Err(Diag::new("E0002", self.span(), "functions can only be declared at top level")
                .help("for a local function use a lambda: `let f = fn(x: Int) => x + 1`"));
        }
        self.expect(Tok::LParen, "`(` to start a lambda: `fn(x) => ...`")?;
        let mut params = Vec::new();
        // `fn((k, v)) => ...`: a tuple pattern as a parameter is unpacked by
        // a `let` at the start of the body.
        let mut unpack: Vec<Stmt> = Vec::new();
        while *self.peek() != Tok::RParen {
            if *self.peek() == Tok::LParen {
                let pat = self.parse_pattern()?;
                let span = pat.span;
                let name = format!("(arg {})", params.len());
                let ty = if self.eat(&Tok::Colon) { Some(self.parse_type()?) } else { None };
                unpack.push(Stmt::LetPat { pat, mutable: false, value: Expr { kind: ExprKind::Var(name.clone()), span } });
                params.push(LambdaParam { name, span, ty });
                if !self.eat(&Tok::Comma) {
                    break;
                }
                continue;
            }
            let (name, span) = self.ident("a parameter name")?;
            self.not_private(&name, span)?;
            let ty = if self.eat(&Tok::Colon) { Some(self.parse_type()?) } else { None };
            params.push(LambdaParam { name, span, ty });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(Tok::RParen, "`)`")?;
        if *self.peek() != Tok::FatArrow {
            return Err(self
                .err_expected("`=>` and the lambda body")
                .help("lambdas are written `fn(x) => expression` or `fn(x) => { ... }`"));
        }
        self.bump();
        let mark = self.names.len();
        self.lambda_depth += 1;
        let body = if *self.peek() == Tok::LBrace {
            self.parse_block().map(|b| Expr { span: b.span, kind: ExprKind::Block(b) })
        } else {
            self.parse_expr()
        };
        self.lambda_depth -= 1;
        let mut body = body?;
        if !unpack.is_empty() {
            let span = body.span;
            unpack.push(Stmt::Expr(body));
            body = Expr { span, kind: ExprKind::Block(Block { stmts: unpack, span }) };
        }
        let names = self.names[mark..].to_vec();
        if self.lambda_depth == 0 {
            self.names.clear();
        }
        Ok(Expr {
            span: start.to(body.span),
            kind: ExprKind::Lambda { params, body: Box::new(body), names },
        })
    }

    fn parse_if(&mut self) -> PResult<Expr> {
        let start = self.bump().span;
        let cond = self.parse_expr()?;
        let then = self.parse_block()?;
        let mut end = then.span;
        let els = if self.eat(&Tok::Else) {
            let e = if *self.peek() == Tok::If {
                self.parse_if()?
            } else {
                let b = self.parse_block()?;
                Expr { span: b.span, kind: ExprKind::Block(b) }
            };
            end = e.span;
            Some(Box::new(e))
        } else {
            None
        };
        Ok(Expr { span: start.to(end), kind: ExprKind::If(Box::new(cond), then, els) })
    }

    fn parse_match(&mut self) -> PResult<Expr> {
        let start = self.bump().span;
        let scrut = self.parse_expr()?;
        self.expect(Tok::LBrace, "`{`")?;
        let mut arms = Vec::new();
        let end;
        loop {
            self.skip_newlines();
            if *self.peek() == Tok::RBrace {
                end = self.bump().span;
                break;
            }
            let pat = self.parse_pattern()?;
            let guard = if self.eat(&Tok::If) { Some(self.parse_expr()?) } else { None };
            self.expect(Tok::FatArrow, "`=>`")?;
            let body = if *self.peek() == Tok::LBrace {
                let b = self.parse_block()?;
                Expr { span: b.span, kind: ExprKind::Block(b) }
            } else if matches!(self.peek(), Tok::Let | Tok::Var | Tok::While | Tok::For) {
                return Err(self
                    .err_expected("an expression after `=>`")
                    .help("an arm that needs statements takes a block: `pattern => { ... }`"));
            } else {
                // An arm is an expression, or one simple statement:
                // `None => return 0`, `Some(d) => total += d`.
                let start = self.span();
                match self.parse_stmt()? {
                    Stmt::Expr(e) => e,
                    s => {
                        let span = start.to(Span::new(self.last_end, self.last_end));
                        Expr { span, kind: ExprKind::Block(Block { stmts: vec![s], span }) }
                    }
                }
            };
            arms.push(Arm { pat, guard, body });
            if !self.eat(&Tok::Comma) && !matches!(self.peek(), Tok::Newline | Tok::RBrace) {
                return Err(self.err_expected("`,` or end of line after match arm"));
            }
        }
        Ok(Expr { span: start.to(end), kind: ExprKind::Match(Box::new(scrut), arms) })
    }

    fn parse_pattern(&mut self) -> PResult<Pattern> {
        self.enter()?;
        let r = self.parse_pattern_inner();
        self.nest -= 1;
        r
    }

    fn parse_pattern_inner(&mut self) -> PResult<Pattern> {
        let span = self.span();
        let kind = match self.peek().clone() {
            Tok::Ident(n) => {
                self.bump();
                if n == "_" {
                    PatKind::Wild
                } else {
                    self.not_private(&n, span)?;
                    PatKind::Bind(n)
                }
            }
            Tok::Int(n) => {
                self.bump();
                PatKind::Int(n)
            }
            Tok::Minus => {
                self.bump();
                match self.peek().clone() {
                    Tok::Int(n) => {
                        self.bump();
                        PatKind::Int(-n)
                    }
                    _ => return Err(self.err_expected("an integer after `-` in pattern")),
                }
            }
            Tok::True | Tok::False => PatKind::Bool(self.bump().tok == Tok::True),
            Tok::Str(parts) => {
                self.bump();
                match parts.as_slice() {
                    [StrPart::Lit(s)] => PatKind::Str(s.clone()),
                    _ => {
                        return Err(Diag::new("E0002", span, "string patterns cannot use interpolation"));
                    }
                }
            }
            Tok::LParen => {
                self.bump();
                let mut subs = Vec::new();
                while *self.peek() != Tok::RParen {
                    subs.push(self.parse_pattern()?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                self.expect(Tok::RParen, "`)`")?;
                if subs.len() == 1 {
                    return Ok(subs.pop().unwrap());
                }
                if subs.is_empty() {
                    // `()` is the only Unit value, so the pattern always matches.
                    return Ok(Pattern { kind: PatKind::Wild, span });
                }
                PatKind::Tuple(subs)
            }
            Tok::TypeIdent(name) => {
                self.bump();
                let mut subs = Vec::new();
                if self.eat(&Tok::LParen) {
                    while *self.peek() != Tok::RParen {
                        subs.push(self.parse_pattern()?);
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                    self.expect(Tok::RParen, "`)`")?;
                }
                PatKind::Variant(name, subs)
            }
            Tok::Float(_) => {
                return Err(Diag::new("E0002", span, "Float values cannot be used as patterns")
                    .help("bind the value with a name and compare it in the arm: `x => if x == 2.0 { ... } else { ... }`"));
            }
            Tok::LBracket => {
                return Err(self
                    .err_expected("a pattern")
                    .help("lists cannot be matched by shape: bind the list to a name and test it in a guard, e.g. `xs if len(xs) == 0 => ...`, or match on `first(xs)`"))
            }
            _ => return Err(self.err_expected("a pattern")),
        };
        Ok(Pattern { kind, span: span.to(Span::new(self.last_end, self.last_end)) })
    }
}
