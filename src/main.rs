// Printing that ignores a closed pipe (`worm check x | head -1`) instead of
// panicking, so the exit code still reports what happened.
macro_rules! out { ($($t:tt)*) => {{ use std::io::Write; let _ = write!(std::io::stdout(), $($t)*); }} }
macro_rules! outln { ($($t:tt)*) => {{ use std::io::Write; let _ = writeln!(std::io::stdout(), $($t)*); }} }
macro_rules! errln { ($($t:tt)*) => {{ use std::io::Write; let _ = writeln!(std::io::stderr(), $($t)*); }} }

mod fmt;
mod ast;
mod check;
mod diag;
mod interp;
mod lexer;
mod parser;

use diag::{json_str, render_human, to_json, Diag, Span};
use std::path::{Path, PathBuf};

const SPEC: &str = include_str!("../SPEC.md");

const USAGE: &str = "\
worm - a language designed to be written, checked and repaired by AI agents

USAGE:
    worm check <file.worm> [--json]            type-check; report every error
    worm fix   <file.worm> [--json]            apply the suggested fixes in place
    worm run   <file.worm> [--allow io,fs] [--json] [-- args...]
      --allow fs:DIR      grant `fs`, but only for files under DIR
      --max-steps N       stop with R0012 after N calls and loop iterations (also for `test`)
      --copies            afterwards, list where shared lists/maps were copied (also for `test`)
      --tree              run on the reference tree-walking interpreter instead of the bytecode VM (also for `test`)
    worm test  <file.worm> [--json] [--all]    run the `test` blocks (--all: also those of imported files)
    worm fmt   <file.worm> [--check]           canonical indentation and blank lines
    worm outline <file.worm>                   signatures, effects and contracts only
    worm spec                                  print the whole language reference

--json      machine-readable diagnostics (with fixes) instead of text
--allow     grant only these effects to `main` (`--allow none` for a pure run);
            without it, `main` gets exactly the effects it declares
";

/// Memory exhaustion ends the run with a message and exit code 1 instead of
/// an abort (and a core file).
struct Guarded;

unsafe impl std::alloc::GlobalAlloc for Guarded {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        let p = unsafe { std::alloc::System.alloc(layout) };
        if p.is_null() {
            out_of_memory(layout.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(p, layout) }
    }
    unsafe fn realloc(&self, p: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        let q = unsafe { std::alloc::System.realloc(p, layout, new_size) };
        if q.is_null() {
            out_of_memory(new_size);
        }
        q
    }
}

fn out_of_memory(_bytes: usize) -> ! {
    use std::io::Write;
    let _ = std::io::stderr().write_all(b"error[R0014]: out of memory: the program needs more memory than is available\n");
    std::process::exit(1)
}

#[global_allocator]
static ALLOC: Guarded = Guarded;

fn main() {
    // The interpreter recurses on the native stack; give it room.
    let child = std::thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(real_main)
        .expect("failed to start interpreter thread");
    let code = child.join().unwrap_or(101);
    std::process::exit(code);
}

/// One source file inside the combined source text of a program.
struct SourceFile {
    /// Path as the user wrote it (root) or as resolved from an import.
    name: String,
    path: PathBuf,
    start: usize,
    end: usize,
}

/// A whole program: the root file plus everything it imports, parsed into
/// one `Program`. Spans are offsets into `src`, the files joined by newlines.
struct Loaded {
    src: String,
    files: Vec<SourceFile>,
    prog: ast::Program,
    main_effects: Option<Vec<String>>,
    diags: Vec<Diag>,
}

impl Loaded {
    /// `--copies`: the places that copied a shared collection, largest first.
    fn print_copies(&self) {
        let all = interp::copies();
        let total: u64 = all.iter().map(|c| c.2).sum();
        if all.is_empty() {
            errln!("copies: no shared list or map was copied");
            return;
        }
        errln!("copies: {} element(s) copied in {} place(s); a list or map is copied when it is changed while another variable, field or closure still holds it", total, all.len());
        for (at, count, elems) in all.iter().take(10) {
            let f = self.file_of(*at);
            let text = &self.src[f.start..f.end];
            let (line, col) = diag::line_col(text, at - f.start);
            let code = text.lines().nth(line - 1).unwrap_or("").trim();
            errln!("  {:>12} elements in {:>8} copies  {}:{}:{}  {}", elems, count, f.name, line, col, code.chars().take(70).collect::<String>());
        }
        if all.len() > 10 {
            errln!("  ... and {} more place(s)", all.len() - 10);
        }
    }

    fn file_of(&self, offset: usize) -> &SourceFile {
        self.files.iter().find(|f| offset <= f.end).unwrap_or(&self.files[0])
    }

    /// The file a diagnostic belongs to, its text, and the diagnostic with
    /// spans made relative to that file.
    fn localize(&self, d: &Diag) -> (&SourceFile, &str, Diag) {
        let f = self.file_of(d.span.start);
        let shift = |s: Span| Span::new(s.start.saturating_sub(f.start), s.end.saturating_sub(f.start));
        let mut local = d.clone();
        local.span = shift(d.span);
        if let Some(fix) = &mut local.fix {
            fix.span = shift(fix.span);
            fix.replacement = diag::clean(&fix.replacement);
        }
        local.message = diag::clean(&d.message);
        local.label = diag::clean(&d.label);
        local.help = d.help.as_deref().map(diag::clean);
        local.trace = d.trace.iter().map(|(n, s)| (diag::clean(n), *s)).collect();
        local.notes = d
            .trace
            .iter()
            .map(|(name, call)| {
                let name = diag::clean(name);
                let cf = self.file_of(call.start);
                let (line, col) = diag::line_col(&self.src[cf.start..cf.end], call.start - cf.start);
                format!("in `{name}`, called at {}:{line}:{col}", cf.name)
            })
            .collect();
        (f, &self.src[f.start..f.end], local)
    }

    fn json(&self, diags: &[Diag]) -> String {
        let items: Vec<String> = diags
            .iter()
            .map(|d| {
                let (f, src, local) = self.localize(d);
                to_json(&local, &f.name, src)
            })
            .collect();
        format!("[{}]", items.join(","))
    }

    fn print_human(&self, diags: &[Diag]) {
        for d in diags {
            let (f, src, local) = self.localize(d);
            errln!("{}", render_human(&local, &f.name, src));
        }
    }

    fn root(&self) -> &SourceFile {
        &self.files[0]
    }
}

fn load(root: &str) -> Result<Loaded, String> {
    let mut l = Loaded { src: String::new(), files: vec![], prog: ast::Program { items: vec![] }, main_effects: None, diags: vec![] };
    let root_path = PathBuf::from(root);
    // (path to read, name to show, span of the `import` that asked for it)
    let mut queue: Vec<(PathBuf, String, Option<Span>)> = vec![(root_path, root.to_string(), None)];
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut parse_errors = false;
    let mut i = 0;
    while i < queue.len() {
        let (path, name, from) = queue[i].clone();
        i += 1;
        let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.contains(&canon) {
            continue;
        }
        seen.push(canon);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => match from {
                None => return Err(format!("cannot read `{name}`: {e}")),
                Some(span) => {
                    l.diags.push(
                        Diag::new("E0506", span, format!("cannot import `{name}`: {e}"))
                            .help("import paths are relative to the file that contains the `import`"),
                    );
                    parse_errors = true;
                    continue;
                }
            },
        };
        let start = l.src.len();
        l.src.push_str(&text);
        let end = l.src.len();
        l.src.push('\n');
        l.files.push(SourceFile { name: name.clone(), path: path.clone(), start, end });
        let (prog, diags, fatal) = parser::parse(&text, start);
        parse_errors |= fatal;
        l.diags.extend(diags);
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        for item in prog.items {
            match item {
                ast::Item::Import(rel, span) => {
                    let target = dir.join(&rel);
                    queue.push((target.clone(), target.to_string_lossy().into_owned(), Some(span)));
                }
                // A library may carry its own demo `main`; only the root
                // file's `main` is the program's entry point.
                ast::Item::Fn(mut f) if from.is_some() && f.name == "main" => {
                    f.name = format!("main (in {name})");
                    l.prog.items.push(ast::Item::Fn(f));
                }
                other => l.prog.items.push(other),
            }
        }
    }
    if !parse_errors {
        let root_end = l.files.first().map_or(0, |f| f.end);
        let r = check::check(&l.prog, &l.src, root_end);
        l.diags.extend(r.diags);
        l.diags.sort_by_key(|d| d.span.start); // in reading order (stable)
        l.main_effects = r.main_effects;
    }
    Ok(l)
}

/// Apply every suggested fix, repeating because one fix can unlock another
/// (for example a second missing effect). Returns how many were applied.
fn apply_fixes(root: &str) -> Result<usize, String> {
    let mut applied = 0;
    for _ in 0..20 {
        let l = load(root)?;
        let mut round = 0;
        for f in &l.files {
            let mut fixes: Vec<(usize, &diag::Fix)> = l
                .diags
                .iter()
                .enumerate()
                .filter_map(|(i, d)| d.fix.as_ref().map(|x| (i, x)))
                .filter(|(_, x)| x.safe && x.span.start >= f.start && x.span.end <= f.end)
                .collect();
            if fixes.is_empty() {
                continue;
            }
            // Apply from the end of the file backwards so offsets stay valid.
            fixes.sort_by(|a, b| b.1.span.start.cmp(&a.1.span.start).then(b.0.cmp(&a.0)));
            let mut text = l.src[f.start..f.end].to_string();
            let mut limit = usize::MAX;
            let mut changed = 0;
            for (_, x) in fixes {
                let (s, e) = (x.span.start - f.start, x.span.end - f.start);
                if e > limit || !text.is_char_boundary(s) || !text.is_char_boundary(e) {
                    continue; // overlaps a fix already applied in this round
                }
                text.replace_range(s..e, &x.replacement);
                limit = s;
                changed += 1;
            }
            if changed > 0 {
                std::fs::write(&f.path, text).map_err(|e| format!("cannot write `{}`: {e}", f.name))?;
                round += changed;
            }
        }
        if round == 0 {
            break;
        }
        applied += round;
    }
    Ok(applied)
}

/// The `//` comment lines directly above `offset`, as written.
fn doc_above(src: &str, offset: usize) -> String {
    let line_start = src[..offset].rfind('\n').map_or(0, |i| i + 1);
    let mut lines: Vec<&str> = Vec::new();
    for line in src[..line_start].lines().rev() {
        if line.trim_start().starts_with("//") {
            lines.push(line.trim());
        } else {
            break;
        }
    }
    lines.reverse();
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// Everything an agent needs to *use* a program without reading it: types,
/// function signatures with effects and contracts, and test names.
fn outline(l: &Loaded) -> String {
    let src = &l.src;
    let mut out = String::new();
    for f in &l.files {
        out += &format!("// ===== {} =====\n", f.name);
        let mut tests: Vec<&str> = Vec::new();
        for item in &l.prog.items {
            let at = match item {
                ast::Item::Fn(d) => d.name_span.start,
                ast::Item::Struct(d) => d.span.start,
                ast::Item::Enum(d) => d.span.start,
                ast::Item::Test(d) => d.span.start,
                ast::Item::Import(_, s) => s.start,
            };
            if at < f.start || at > f.end {
                continue;
            }
            match item {
                ast::Item::Fn(d) if d.is_const => {
                    let start = src[..d.name_span.start].rfind("const").unwrap_or(d.name_span.start);
                    let start = if src[..start].trim_end().ends_with("private") {
                        src[..start].rfind("private").unwrap_or(start)
                    } else {
                        start
                    };
                    let line = src[f.start..start].matches('\n').count() + 1;
                    out += &format!("{}{}    // line {line}\n\n", doc_above(src, start), &src[start..d.sig_end.max(start)]);
                }
                ast::Item::Fn(d) => {
                    let start = src[..d.name_span.start].rfind("fn").unwrap_or(d.name_span.start);
                    let start = if src[..start].trim_end().ends_with("private") {
                        src[..start].rfind("private").unwrap_or(start)
                    } else {
                        start
                    };
                    // A body that did not parse still has its signature and contracts.
                    let end = if d.broken {
                        d.sig_end + src[d.sig_end..].find('{').unwrap_or(0)
                    } else {
                        d.body.span.start
                    };
                    let sig = src[start..end.max(start)].trim_end();
                    let sig = sig.lines().map(str::trim_end).collect::<Vec<_>>().join("\n");
                    // The line number lets a reader jump straight to the body.
                    let line = src[f.start..start].matches('\n').count() + 1;
                    let mut lines = sig.splitn(2, '\n');
                    let first = lines.next().unwrap_or("");
                    let rest = lines.next().map(|r| format!("\n{r}")).unwrap_or_default();
                    out += &format!("{}{first}    // line {line}{rest}\n\n", doc_above(src, start));
                }
                ast::Item::Struct(d) => {
                    let start = src[..d.span.start].rfind("struct").unwrap_or(d.span.start);
                    let start = if src[..start].trim_end().ends_with("private") { src[..start].rfind("private").unwrap_or(start) } else { start };
                    let end = src[d.span.end..].find('}').map_or(f.end, |i| d.span.end + i + 1);
                    out += &format!("{}{}\n\n", doc_above(src, start), &src[start..end]);
                }
                ast::Item::Enum(d) => {
                    let start = src[..d.span.start].rfind("enum").unwrap_or(d.span.start);
                    let start = if src[..start].trim_end().ends_with("private") { src[..start].rfind("private").unwrap_or(start) } else { start };
                    let end = src[d.span.end..].find('}').map_or(f.end, |i| d.span.end + i + 1);
                    out += &format!("{}{}\n\n", doc_above(src, start), &src[start..end]);
                }
                ast::Item::Test(d) => tests.push(&d.name),
                ast::Item::Import(..) => {}
            }
        }
        if !tests.is_empty() {
            out += &format!("// tests: {}\n\n", tests.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", "));
        }
    }
    out
}

/// Stack of the thread that runs the interpreter. Only touched pages are
/// really allocated.
pub const STACK_SIZE: usize = 2 << 30;

fn real_main() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = argv.first().map(|s| s.as_str()) else {
        out!("{USAGE}");
        return 2;
    };
    let mut json = false;
    let mut all = false;
    let mut copies = false;
    let mut tree = false;
    let mut check_only = false;
    let mut fs_root: Option<PathBuf> = None;
    const DEFAULT_TEST_STEPS: u64 = 500_000_000;
    let mut max_steps = u64::MAX;
    let mut allow: Option<Vec<String>> = None;
    let mut file: Option<String> = None;
    let mut prog_args: Vec<String> = Vec::new();
    let mut it = argv[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--all" => all = true,
            "--copies" => copies = true,
            "--tree" => tree = true,
            "--check" => check_only = true,
            "--max-steps" => match it.next().and_then(|v| v.replace('_', "").parse::<u64>().ok()) {
                Some(n) => max_steps = n,
                None => {
                    errln!("--max-steps needs a number, e.g. `--max-steps 1000000`");
                    return 2;
                }
            },
            "--allow" => match it.next() {
                Some(v) => {
                    if allow.is_some() {
                        errln!("--allow was given twice; list everything in one: `--allow io,fs:DIR`");
                        return 2;
                    }
                    if v.matches("fs:").count() > 1 {
                        errln!("--allow takes one `fs:DIR`; grant a common parent directory instead");
                        return 2;
                    }
                    let mut list: Vec<String> =
                        v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty() && s != "none").collect();
                    // `fs:DIR` grants `fs`, confined to DIR.
                    for item in &mut list {
                        if let Some(dir) = item.strip_prefix("fs:") {
                            match std::fs::canonicalize(dir) {
                                Ok(p) if p.is_dir() => fs_root = Some(p),
                                _ => {
                                    errln!("--allow fs:{dir}: `{dir}` is not an existing directory");
                                    return 2;
                                }
                            }
                            *item = "fs".to_string();
                        }
                    }
                    if let Some(bad) = list.iter().find(|e| !check::EFFECTS.contains(&e.as_str())) {
                        errln!("unknown effect `{bad}` in --allow; effects are: {}, or `none`", check::EFFECTS.join(", "));
                        return 2;
                    }
                    allow = Some(list)
                }
                None => {
                    errln!("--allow needs a value, e.g. `--allow io,fs` or `--allow none`");
                    return 2;
                }
            },
            "--" => {
                prog_args = it.cloned().collect();
                break;
            }
            s if file.is_none() && !s.starts_with("--") => file = Some(s.to_string()),
            other => {
                errln!("unexpected argument `{other}`\n\n{USAGE}");
                return 2;
            }
        }
    }

    match cmd {
        "spec" => {
            out!("{SPEC}");
            return 0;
        }
        "help" | "--help" | "-h" => {
            out!("{USAGE}");
            return 0;
        }
        "fmt" => {
            let Some(file) = file else {
                errln!("missing file\n\n{USAGE}");
                return 2;
            };
            let text = match std::fs::read_to_string(&file) {
                Ok(t) => t,
                Err(e) => {
                    errln!("cannot read `{file}`: {e}");
                    return 2;
                }
            };
            // A file that does not parse has no trustworthy shape to format.
            let (_, diags, _) = parser::parse(&text, 0);
            if !diags.is_empty() {
                errln!("cannot format `{file}`: it has {} syntax error(s); run `worm check {file}` first", diags.len());
                return 1;
            }
            return match fmt::format(&text) {
                Err(e) => {
                    errln!("{e}");
                    1
                }
                Ok(new) if new == text => {
                    outln!("already formatted: {file}");
                    0
                }
                Ok(_) if check_only => {
                    outln!("needs formatting: {file}");
                    1
                }
                Ok(new) => match std::fs::write(&file, new) {
                    Ok(()) => {
                        outln!("formatted {file}");
                        0
                    }
                    Err(e) => {
                        errln!("cannot write `{file}`: {e}");
                        2
                    }
                },
            };
        }
        "check" | "run" | "test" | "fix" | "outline" => {}
        other => {
            errln!("unknown command `{other}`\n\n{USAGE}");
            return 2;
        }
    }
    let Some(file) = file else {
        errln!("missing file\n\n{USAGE}");
        return 2;
    };
    let mut applied = 0;
    if cmd == "fix" {
        applied = match apply_fixes(&file) {
            Ok(n) => n,
            Err(e) => {
                errln!("error: {e}");
                return 2;
            }
        };
    }
    let mut l = match load(&file) {
        Ok(l) => l,
        Err(e) => {
            errln!("error: {e}");
            return 2;
        }
    };

    match cmd {
        "outline" => {
            out!("{}", outline(&l));
            if l.diags.is_empty() {
                0
            } else {
                errln!("note: this program has {} error(s); run `worm check`", l.diags.len());
                1
            }
        }
        "check" | "fix" => {
            let ok = l.diags.is_empty();
            if cmd == "fix" && !json {
                outln!("applied {applied} fix(es) to {}", l.root().name);
            }
            if json {
                let effects = match &l.main_effects {
                    Some(e) => format!("[{}]", e.iter().map(|s| json_str(s)).collect::<Vec<_>>().join(",")),
                    None => "null".into(),
                };
                outln!(
                    "{{\"ok\":{ok},\"file\":{},\"fixes_applied\":{applied},\"main_effects\":{effects},\"diagnostics\":{}}}",
                    json_str(&l.root().name),
                    l.json(&l.diags)
                );
            } else if ok {
                let name = &l.root().name;
                match &l.main_effects {
                    Some(e) if e.is_empty() => outln!("ok: {name} (main is pure)"),
                    Some(e) => outln!("ok: {name} (main effects: {})", e.join(", ")),
                    None => outln!("ok: {name} (no main)"),
                }
            } else {
                l.print_human(&l.diags);
                errln!("{} error(s)", l.diags.len());
            }
            if ok {
                0
            } else {
                1
            }
        }
        "run" => {
            if l.diags.is_empty() {
                let main = l.prog.items.iter().find_map(|i| match i {
                    ast::Item::Fn(f) if f.name == "main" => Some(f),
                    _ => None,
                });
                match main {
                    None => l.diags.push(
                        Diag::new("E0505", Span::new(0, 0), "this program has no `main` function")
                            .help("add `fn main() ! io { ... }`, or use `worm test` to run its tests"),
                    ),
                    Some(f) => {
                        if let Some(granted) = &allow {
                            for eff in l.main_effects.clone().unwrap_or_default() {
                                if !granted.contains(&eff) {
                                    l.diags.push(
                                        Diag::new(
                                            "E0303",
                                            f.name_span,
                                            format!("`main` needs effect `{eff}`, which was not granted"),
                                        )
                                        .help(format!("run with `--allow {eff}` to grant it")),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            if !l.diags.is_empty() {
                if json {
                    errln!("{{\"ok\":false,\"diagnostics\":{}}}", l.json(&l.diags));
                } else {
                    l.print_human(&l.diags);
                    errln!("{} error(s)", l.diags.len());
                }
                return 1;
            }
            ast::mark_last_uses(&mut l.prog);
            let code = if tree { None } else { interp::compile(&l.prog) };
            let mut interp = interp::Interp::new(&l.prog, &l.src, prog_args);
            interp.code = code.as_ref();
            interp.fs_root = fs_root.clone();
            interp.steps_left = max_steps;
            if copies {
                interp::record_copies();
            }
            let outcome = interp.run_main();
            if copies {
                l.print_copies();
            }
            match outcome {
                Ok(()) => 0,
                Err(d) => {
                    if json {
                        errln!("{{\"ok\":false,\"diagnostics\":{}}}", l.json(&[d]));
                    } else if d.code == "R0009" {
                        // The program's own way of failing: its message, nothing else.
                        errln!("error: {}", d.help.as_deref().unwrap_or(&d.message));
                    } else {
                        l.print_human(&[d]);
                    }
                    1
                }
            }
        }
        _ => {
            if !l.diags.is_empty() {
                if json {
                    outln!(
                        "{{\"ok\":false,\"passed\":0,\"failed\":0,\"diagnostics\":{},\"tests\":[]}}",
                        l.json(&l.diags)
                    );
                } else {
                    l.print_human(&l.diags);
                    errln!("{} error(s)", l.diags.len());
                }
                return 1;
            }
            // Only the tests of the file that was asked for, not of its imports.
            let root_end = l.root().end;
            ast::mark_last_uses(&mut l.prog);
            let code = if tree { None } else { interp::compile(&l.prog) };
            let mut interp = interp::Interp::new(&l.prog, &l.src, prog_args);
            interp.code = code.as_ref();
            if copies {
                interp::record_copies();
            }
            interp.fs_root = fs_root.clone();
            interp.steps_left = max_steps;
            interp.print_to_stderr = json;
            let mut results: Vec<(String, Option<Diag>)> = Vec::new();
            for item in &l.prog.items {
                if let ast::Item::Test(t) = item {
                    if all || t.span.start <= root_end {
                        // With `--allow`, a test may only use the granted effects.
                        let denied = allow.as_ref().and_then(|granted| {
                            t.effects.iter().find(|(e, _)| !granted.contains(e)).map(|(e, _)| {
                                Diag::new("E0303", t.span, format!("this test needs effect `{e}`, which was not granted"))
                                    .help(format!("run with `--allow {e}` to grant it"))
                            })
                        });
                        let outcome = match denied {
                            Some(d) => Some(d),
                            None => match (&t.fails, {
                                // Each test has its own budget; by default a generous
                                // one, so a test that never ends is reported, not waited for.
                                interp.steps_left = if max_steps == u64::MAX { DEFAULT_TEST_STEPS } else { max_steps };
                                interp.run_test(t).err()
                            }) {
                                (None, outcome) => outcome,
                                (Some((code, _)), Some(d)) if d.code == code => None,
                                (Some((code, _)), Some(d)) => {
                                    let got = d.code.to_string();
                                    Some(d.help(format!("this test is declared `fails {code}`, but it stopped with {got}")))
                                }
                                (Some((code, sp)), None) => Some(
                                    Diag::new("R0011", *sp, format!("this test should stop with {code}, but it ran to the end"))
                                        .help("the failure the test describes did not happen"),
                                ),
                            },
                        };
                        results.push((t.name.clone(), outcome));
                    }
                }
            }
            if copies {
                l.print_copies();
            }
            let failed = results.iter().filter(|(_, d)| d.is_some()).count();
            let passed = results.len() - failed;
            if json {
                let tests: Vec<String> = results
                    .iter()
                    .map(|(n, d)| {
                        format!(
                            "{{\"name\":{},\"ok\":{},\"diagnostic\":{}}}",
                            json_str(n),
                            d.is_none(),
                            d.as_ref()
                                .map(|d| {
                                    let (f, src, local) = l.localize(d);
                                    to_json(&local, &f.name, src)
                                })
                                .unwrap_or_else(|| "null".into())
                        )
                    })
                    .collect();
                outln!(
                    "{{\"ok\":{},\"passed\":{passed},\"failed\":{failed},\"diagnostics\":[],\"tests\":[{}]}}",
                    failed == 0,
                    tests.join(",")
                );
            } else {
                for (n, d) in &results {
                    match d {
                        None => outln!("ok    {n}"),
                        Some(d) => {
                            outln!("FAIL  {n}");
                            l.print_human(std::slice::from_ref(d));
                        }
                    }
                }
                outln!("{passed} passed, {failed} failed");
            }
            if failed == 0 {
                0
            } else {
                1
            }
        }
    }
}
