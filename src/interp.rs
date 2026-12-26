//! Tree-walking interpreter. It only ever runs programs that passed the
//! checker, so type errors here are internal bugs (`unreachable!`).
//! Values have value semantics: lists, maps and structs are copy-on-write.

use crate::ast::*;
use crate::diag::{Diag, Span};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::rc::Rc;

#[path = "vm.rs"]
mod vm;
pub use vm::{compile, Code};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    Bool(bool),
    Int(i64),
    Str(Rc<String>),
}

#[derive(Debug)]
pub struct Closure<'a> {
    params: &'a [LambdaParam],
    body: &'a Expr,
    env: Vec<(&'a str, Value<'a>)>,
    /// The compiled body, for a closure made by the bytecode backend.
    proto: u32,
}

impl PartialEq for Closure<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

#[derive(Debug, PartialEq)]
pub enum Value<'a> {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(Rc<String>),
    Unit,
    List(Rc<Vec<Value<'a>>>),
    Map(Rc<BTreeMap<Key, Value<'a>>>),
    Tuple(Rc<Vec<Value<'a>>>),
    // Type, field and variant names point into the program text: building a
    // value never allocates for its name.
    Struct(Rc<StructVal<'a>>),
    Variant(Rc<VariantVal<'a>>),
    Closure(Rc<Closure<'a>>),
    /// A top-level or built-in function used as a value.
    FnRef(&'a String),
}

// Copying a list copies its elements one by one, and most elements are
// numbers: those are copied without looking at a reference count.
impl<'a> Clone for Value<'a> {
    #[inline(always)]
    fn clone(&self) -> Self {
        match self {
            Value::Int(n) => Value::Int(*n),
            Value::Float(x) => Value::Float(*x),
            Value::Bool(b) => Value::Bool(*b),
            Value::Unit => Value::Unit,
            shared => shared.share(),
        }
    }
}

impl<'a> Value<'a> {
    #[inline(never)]
    fn share(&self) -> Self {
        match self {
            Value::Str(r) => Value::Str(r.clone()),
            Value::List(r) => Value::List(r.clone()),
            Value::Map(r) => Value::Map(r.clone()),
            Value::Tuple(r) => Value::Tuple(r.clone()),
            Value::Struct(r) => Value::Struct(r.clone()),
            Value::Variant(r) => Value::Variant(r.clone()),
            Value::Closure(r) => Value::Closure(r.clone()),
            Value::FnRef(n) => Value::FnRef(n),
            Value::Int(n) => Value::Int(*n),
            Value::Float(x) => Value::Float(*x),
            Value::Bool(b) => Value::Bool(*b),
            Value::Unit => Value::Unit,
        }
    }
}

// Every variant holds one word, so a value is 16 bytes: a list of a
// million integers takes 16 MB, and moving a value moves two words.
const _: () = assert!(std::mem::size_of::<Value>() == 16);

#[derive(Clone, Debug, PartialEq)]
pub struct StructVal<'a> {
    pub name: &'a str,
    pub fields: Vec<(&'a str, Value<'a>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VariantVal<'a> {
    pub name: &'a str,
    pub fields: Vec<Value<'a>>,
}

fn struct_val<'a>(name: &'a str, fields: Vec<(&'a str, Value<'a>)>) -> Value<'a> {
    Value::Struct(Rc::new(StructVal { name, fields }))
}

/// Shortest text that reads back as the same Float; always has a `.` or
/// an exponent so it never looks like an Int.
fn fmt_float(f: f64) -> String {
    format!("{f:?}")
}

/// Text of a value as `print` and interpolation show it.
pub fn display(v: &Value) -> String {
    match v {
        Value::Str(s) => s.to_string(),
        other => repr(other),
    }
}

thread_local! {
    static REPR_CAP: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_STR) };
    /// `--copies`: where shared collections were copied before a change
    /// (source offset -> number of copies, elements copied).
    static COPY_LOG: std::cell::RefCell<Option<std::collections::HashMap<usize, (u64, u64)>>> = const { std::cell::RefCell::new(None) };
    static COPY_AT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A value as shown inside an error message: cut off when very long.
fn brief(v: &Value) -> String {
    const CAP: usize = 2000;
    REPR_CAP.with(|c| c.set(CAP));
    let mut text = repr(v);
    REPR_CAP.with(|c| c.set(MAX_STR));
    if text.len() > CAP {
        let mut cut = CAP;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str(" ...");
    }
    text
}

fn repr(v: &Value) -> String {
    let mut out = String::new();
    write_repr(v, &mut out);
    out
}

/// Appends to one buffer: building a String per level made deeply nested
/// values quadratic to print.
fn write_repr(v: &Value, out: &mut String) {
    // A value with shared parts can be astronomically larger as text than
    // in memory: stop at the cap; the callers report it.
    if out.len() > REPR_CAP.with(|c| c.get()) {
        return;
    }
    fn list<'v, 'a: 'v>(items: impl Iterator<Item = &'v Value<'a>>, out: &mut String) {
        for (i, x) in items.enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            write_repr(x, out);
        }
    }
    match v {
        Value::Int(n) => out.push_str(&n.to_string()),
        Value::Float(f) => out.push_str(&fmt_float(*f)),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Str(s) => {
            // As it would be written in Worm source.
            out.push('"');
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '{' => out.push_str("\\{"),
                    '}' => out.push_str("\\}"),
                    '\n' => out.push_str("\\n"),
                    '\t' => out.push_str("\\t"),
                    '\r' => out.push_str("\\r"),
                    '\0' => out.push_str("\\0"),
                    c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        Value::Unit => out.push_str("()"),
        Value::List(items) => {
            out.push('[');
            list(items.iter(), out);
            out.push(']');
        }
        Value::Map(m) => {
            out.push('{');
            for (i, (k, v)) in m.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_repr(&key_value(k), out);
                out.push_str(": ");
                write_repr(v, out);
            }
            out.push('}');
        }
        Value::Tuple(items) => {
            out.push('(');
            list(items.iter(), out);
            if items.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        Value::Struct(sv) => {
            let (name, fields) = (sv.name, &sv.fields);
            if name.contains(crate::diag::PRIVATE_MARK) {
                out.push_str(&crate::diag::clean(name));
            } else {
                out.push_str(name);
            }
            out.push('(');
            for (i, (k, v)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(k);
                out.push_str(": ");
                write_repr(v, out);
            }
            out.push(')');
        }
        Value::Variant(vv) => {
            let (name, fields) = (vv.name, &vv.fields);
            if name.contains(crate::diag::PRIVATE_MARK) {
                out.push_str(&crate::diag::clean(name));
            } else {
                out.push_str(name);
            }
            if !fields.is_empty() {
                out.push('(');
                list(fields.iter(), out);
                out.push(')');
            }
        }
        Value::Closure(c) => {
            out.push_str("fn(");
            let names: Vec<&str> = c.params.iter().map(|p| if p.name.starts_with('(') { "_" } else { p.name.as_str() }).collect();
            out.push_str(&names.join(", "));
            out.push(')');
        }
        Value::FnRef(n) => {
            out.push_str("fn ");
            out.push_str(&crate::diag::clean(n));
        }
    }
}

fn variant<'a>(name: &'a str, fields: Vec<Value<'a>>) -> Value<'a> {
    Value::Variant(Rc::new(VariantVal { name, fields }))
}
fn str_val<'a>(s: impl Into<String>) -> Value<'a> {
    Value::Str(Rc::new(s.into()))

}
fn list_val<'a>(v: Vec<Value<'a>>) -> Value<'a> {
    Value::List(Rc::new(v))
}
fn to_key(v: &Value) -> Key {
    match v {
        Value::Int(n) => Key::Int(*n),
        Value::Str(s) => Key::Str(s.clone()),
        Value::Bool(b) => Key::Bool(*b),
        // Only reachable through a generic function that used its type
        // parameter as a key; the built-ins refuse such keys before this.
        other => Key::Str(Rc::new(format!("\u{0}{}", repr(other)))),
    }
}
fn key_value<'a>(k: &Key) -> Value<'a> {
    match k {
        Key::Int(n) => Value::Int(*n),
        Key::Str(s) => Value::Str(s.clone()),
        Key::Bool(b) => Value::Bool(*b),
    }
}

enum Ctrl<'a> {
    Return(Value<'a>),
    Break,
    Continue,
    Err(Box<Diag>),
}

type R<'a, T> = Result<T, Ctrl<'a>>;

fn rt<'a>(code: &'static str, span: Span, msg: impl Into<String>) -> Ctrl<'a> {
    Ctrl::Err(Box::new(Diag::new(code, span, msg)))
}

struct Env<'a> {
    vars: Vec<(&'a str, Value<'a>)>,
    marks: Vec<usize>,
}

impl<'a> Env<'a> {
    fn new() -> Self {
        Env { vars: Vec::new(), marks: Vec::new() }
    }
    fn push(&mut self) {
        self.marks.push(self.vars.len());
    }
    fn pop(&mut self) {
        let m = self.marks.pop().unwrap();
        self.vars.truncate(m);
    }
    fn declare(&mut self, name: &'a str, v: Value<'a>) {
        if name != "_" {
            self.vars.push((name, v));
        }
    }
    fn get(&self, name: &str) -> Option<&Value<'a>> {
        self.vars.iter().rev().find(|(n, _)| *n == name).map(|(_, v)| v)
    }
    fn get_mut(&mut self, name: &str) -> &mut Value<'a> {
        &mut self.vars.iter_mut().rev().find(|(n, _)| *n == name).expect("checked variable").1
    }
}

enum Acc<'a> {
    Field(&'a str),
    Index(Value<'a>, Span),
}

const MAX_DEPTH: usize = 100_000;
/// Part of the interpreter thread's stack (see `STACK_SIZE`) that calls may use.
const STACK_BUDGET: usize = crate::STACK_SIZE / 8 * 7;
/// Largest list `range` builds and widest string `pad_*` produces.
const MAX_ITEMS: i64 = 100_000_000;
/// The longest text a program may build, in bytes.
const MAX_STR: usize = 256 << 20;
/// Built-ins whose work grows with the size of their arguments; that work
/// counts against `--max-steps`.
const HEAVY: &[&str] = &["chars", "split", "join", "replace", "sort", "reverse", "zip", "enumerate", "keys", "values", "lines", "entries", "upper", "lower", "contains", "index_of", "trim"];

/// A small, fast hash for the name tables (FNV-1a). Names come from the
/// program itself, so resistance to crafted collisions is not needed.
#[derive(Default, Clone, Copy)]
struct FastHash;
struct Fnv(u64);
impl std::hash::BuildHasher for FastHash {
    type Hasher = Fnv;
    fn build_hasher(&self) -> Fnv {
        Fnv(0xcbf29ce484222325)
    }
}
impl std::hash::Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ *b as u64).wrapping_mul(0x100000001b3);
        }
    }
}

pub struct Interp<'a> {
    src: &'a str,
    fns: HashMap<&'a str, &'a FnDecl, FastHash>,
    /// Constants, each computed at its first use and then kept.
    consts: HashMap<&'a str, Option<Value<'a>>, FastHash>,
    structs: HashMap<&'a str, &'a StructDecl, FastHash>,
    env_pool: Vec<Env<'a>>,
    depth: usize,
    stack_floor: usize,
    /// Calls and loop iterations still allowed (`--max-steps`).
    pub steps_left: u64,
    /// Directory file access is confined to (`--allow fs:DIR`).
    pub fs_root: Option<std::path::PathBuf>,
    args: Vec<String>,
    /// Variants that carry data; their bare name is a constructor function.
    payload_variants: std::collections::HashSet<&'a str>,
    /// Send `print` output to stderr (keeps `worm test --json` output clean).
    pub print_to_stderr: bool,
    /// The program as bytecode; without it the tree walker runs.
    pub code: Option<&'a Code<'a>>,
    /// Register frames of finished calls, kept for reuse.
    frames: Vec<Vec<Value<'a>>>,
    path_buf: Vec<Acc<'a>>,
}

impl<'a> Interp<'a> {
    pub fn new(prog: &'a Program, src: &'a str, args: Vec<String>) -> Self {
        let mut fns = HashMap::default();
        let mut structs = HashMap::default();
        let mut consts = HashMap::default();
        let mut payload_variants = std::collections::HashSet::new();
        for item in &prog.items {
            match item {
                Item::Fn(f) => {
                    if f.is_const {
                        consts.insert(f.name.as_str(), None);
                    }
                    fns.insert(f.name.as_str(), f);
                }
                Item::Struct(s) => {
                    structs.insert(s.name.as_str(), s);
                }
                Item::Enum(e) => {
                    payload_variants.extend(e.variants.iter().filter(|v| !v.fields.is_empty()).map(|v| v.name.as_str()));
                }
                _ => {}
            }
        }
        Interp { src, fns, consts, structs, env_pool: Vec::new(), payload_variants, depth: 0, stack_floor: 0, steps_left: u64::MAX, fs_root: None, args, print_to_stderr: false, code: None, frames: Vec::new(), path_buf: Vec::new() }
    }

    pub fn run_main(&mut self) -> Result<(), Diag> {
        let f = *self.fns.get("main").expect("main checked by caller");
        self.mark_stack();
        let out = self.call_fn(f, vec![], f.name_span);
        let _ = std::io::stdout().flush();
        match out {
            Ok(Value::Variant(v)) if v.name == "Err" => Err(Diag::new(
                "R0009",
                f.name_span,
                format!("`main` returned an error: {}", display(&v.fields[0])),
            )
            .help(display(&v.fields[0]))),
            Ok(_) => Ok(()),
            Err(Ctrl::Err(d)) => Err(*d),
            Err(_) => unreachable!("control flow escaped main"),
        }
    }

    /// With `--allow fs:DIR`, is `path` inside DIR (after resolving `..` and links)?
    fn path_allowed(&self, path: &str) -> bool {
        let Some(root) = &self.fs_root else { return true };
        let p = std::path::Path::new(path);
        // A file that does not exist yet is judged by its directory.
        if let Ok(c) = std::fs::canonicalize(p) {
            return c.starts_with(root);
        }
        // It does not exist. A link that points nowhere could still be
        // written through, to wherever it points: never follow one.
        if std::fs::symlink_metadata(p).is_ok() {
            return false;
        }
        // Otherwise judge it by the nearest directory that does exist; the
        // missing rest of the path must be plain names.
        let mut rest: Vec<std::path::Component> = Vec::new();
        let mut cur = p;
        loop {
            match cur.file_name() {
                Some(_) => rest.extend(cur.components().next_back()),
                None => return false, // ends in `..` or is empty
            }
            let parent = match cur.parent() {
                Some(d) if !d.as_os_str().is_empty() => d,
                _ => std::path::Path::new("."),
            };
            if std::fs::symlink_metadata(parent).is_ok() {
                return match std::fs::canonicalize(parent) {
                    Ok(c) => c.starts_with(root) && rest.iter().all(|c| matches!(c, std::path::Component::Normal(_))),
                    Err(_) => false,
                };
            }
            if parent == std::path::Path::new(".") {
                return false;
            }
            cur = parent;
        }
    }

    /// Was a step budget set? (Without one the counter starts at the
    /// largest number and never gets near this.)
    #[inline]
    fn limited(&self) -> bool {
        self.steps_left < u64::MAX / 2
    }

    /// Call a function value with one argument (no argument list is built
    /// for a compiled closure).
    fn call1(&mut self, f: &Value<'a>, x: Value<'a>, span: Span) -> R<'a, Value<'a>> {
        if let (Value::Closure(c), Some(code)) = (f, self.code) {
            let mut frame = self.frames.pop().unwrap_or_default();
            frame.push(x);
            return self.vm_closure_frame(code, c, frame, span);
        }
        self.call_value(f, vec![x], span)
    }

    fn call2(&mut self, f: &Value<'a>, x: Value<'a>, y: Value<'a>, span: Span) -> R<'a, Value<'a>> {
        if let (Value::Closure(c), Some(code)) = (f, self.code) {
            let mut frame = self.frames.pop().unwrap_or_default();
            frame.push(x);
            frame.push(y);
            return self.vm_closure_frame(code, c, frame, span);
        }
        self.call_value(f, vec![x, y], span)
    }

    /// One unit of work (a call or a loop iteration) against `--max-steps`.
    #[inline]
    fn tick(&mut self, span: Span) -> R<'a, ()> {
        if self.steps_left == 0 {
            return Err(Ctrl::Err(Box::new(
                Diag::new("R0012", span, "step budget exhausted")
                    .label("stopped here")
                    .help("the step limit ran out (`--max-steps N`; tests get 500,000,000 by default); look for a loop or recursion that does not end"),
            )));
        }
        self.steps_left -= 1;
        Ok(())
    }

    /// Remember where the stack is now; calls may use `STACK_BUDGET` below it.
    fn mark_stack(&mut self) {
        let marker = 0u8;
        self.stack_floor = (&marker as *const u8 as usize).saturating_sub(STACK_BUDGET);
    }

    pub fn run_test(&mut self, t: &'a TestDecl) -> Result<(), Diag> {
        self.depth = 0;
        self.mark_stack();
        if let Some(code) = self.code {
            return self.vm_test(code, t);
        }
        let mut env = Env::new();
        match self.eval_block(&t.body, &mut env) {
            Ok(_) | Err(Ctrl::Return(_)) => Ok(()),
            Err(Ctrl::Err(d)) => Err(*d),
            Err(_) => unreachable!("control flow escaped test"),
        }
    }

    fn text(&self, span: Span) -> &str {
        self.src.get(span.start..span.end).unwrap_or("")
    }

    fn enter(&mut self, what: &str, span: Span) -> R<'a, ()> {
        // Two limits: a count, and the real stack of the interpreter (how
        // much one Worm call needs depends on what the call looks like).
        self.tick(span)?;
        let marker = 0u8;
        let here = &marker as *const u8 as usize;
        if self.depth >= MAX_DEPTH || here < self.stack_floor {
            let depth = self.depth;
            return Err(Ctrl::Err(Box::new(
                Diag::new("R0008", span, format!("stack overflow: {depth} nested calls"))
                    .label(if what.is_empty() { "while calling a lambda".to_string() } else { format!("while calling `{what}`") })
                    .help("check that the recursion has a base case, or rewrite it as a loop"),
            )));
        }
        self.depth += 1;
        Ok(())
    }

    fn call_fn(&mut self, f: &'a FnDecl, args: Vec<Value<'a>>, call_span: Span) -> R<'a, Value<'a>> {
        if let Some(code) = self.code {
            return self.vm_fn(code, &f.name, args, call_span);
        }
        self.enter(&f.name, call_span)?;
        // Reuse the allocations of finished calls.
        let mut env = self.env_pool.pop().unwrap_or_else(Env::new);
        let mut r = self.call_fn_inner(f, args, call_span, &mut env);
        env.vars.clear();
        env.marks.clear();
        self.env_pool.push(env);
        self.depth -= 1;
        if let Err(Ctrl::Err(d)) = &mut r {
            if d.trace.len() < 8 && call_span != f.name_span {
                d.trace.push((f.name.clone(), call_span));
            }
        }
        r
    }

    fn call_fn_inner(
        &mut self,
        f: &'a FnDecl,
        args: Vec<Value<'a>>,
        call_span: Span,
        env: &mut Env<'a>,
    ) -> R<'a, Value<'a>> {
        env.push();
        for (p, v) in f.params.iter().zip(args) {
            env.declare(&p.name, v);
        }
        for r in &f.requires {
            if self.eval_expr(r, env)? != Value::Bool(true) {
                let shown: Vec<String> =
                    env.vars.iter().map(|(n, v)| format!("{n} = {}", brief(v))).collect();
                return Err(Ctrl::Err(Box::new(
                    Diag::new(
                        "R0004",
                        call_span,
                        format!("precondition of `{}` violated: `{}`", f.name, self.text(r.span)),
                    )
                    .label("this call breaks the contract")
                    .help(format!("the caller must guarantee the condition; arguments were: {}", shown.join(", "))),
                )));
            }
        }
        let result = match self.eval_block(&f.body, env) {
            Ok(v) | Err(Ctrl::Return(v)) => v,
            Err(e) => return Err(e),
        };
        let returns_unit = f.ret.as_ref().map_or(true, |t| t.name == "Unit");
        let result = if returns_unit { Value::Unit } else { result };
        if !f.ensures.is_empty() {
            env.push();
            env.declare("result", result.clone());
            for r in &f.ensures {
                if self.eval_expr(r, env)? != Value::Bool(true) {
                    return Err(Ctrl::Err(Box::new(
                        Diag::new(
                            "R0005",
                            r.span,
                            format!("postcondition of `{}` violated: `{}`", f.name, self.text(r.span)),
                        )
                        .label("this does not hold")
                        .help(format!("the bug is inside `{}`; it returned {}", f.name, brief(&result))),
                    )));
                }
            }
        }
        Ok(result)
    }

    /// Call a function value (closure or named function).
    /// A name that is not a local variable: a constant or a function.
    fn global(&mut self, n: &'a String, span: Span) -> R<'a, Value<'a>> {
        if self.consts.is_empty() {
            return Ok(Value::FnRef(n));
        }
        Ok(self.constant(n, span)?.unwrap_or(Value::FnRef(n)))
    }

    /// The value of constant `n`, computed at its first use; `None` when
    /// `n` is not a constant.
    fn constant(&mut self, n: &'a str, span: Span) -> R<'a, Option<Value<'a>>> {
        match self.consts.get(n) {
            None => Ok(None),
            Some(Some(v)) => Ok(Some(v.clone())),
            Some(None) => {
                let f = self.fns[n];
                let v = self.call_fn(f, vec![], span)?;
                self.consts.insert(n, Some(v.clone()));
                Ok(Some(v))
            }
        }
    }

    fn call_value(&mut self, f: &Value<'a>, args: Vec<Value<'a>>, span: Span) -> R<'a, Value<'a>> {
        match f {
            Value::Closure(c) if c.proto != vm::NO_PROTO => {
                let code = self.code.expect("compiled closure");
                self.vm_closure(code, c, args, span)
            }
            Value::Closure(c) => {
                self.enter("", span)?;
                let mut env = Env { vars: c.env.clone(), marks: Vec::new() };
                env.push();
                for (p, v) in c.params.iter().zip(args) {
                    env.declare(&p.name, v);
                }
                let r = self.eval_expr(c.body, &mut env);
                self.depth -= 1;
                r
            }
            Value::FnRef(name) => match self.fns.get(name.as_str()).copied() {
                Some(decl) => self.call_fn(decl, args, span),
                // A variant constructor used as a function: `map(xs, Leaf)`.
                None if name.starts_with(|c: char| c.is_ascii_uppercase()) => Ok(variant(name, args)),
                None => self.call_builtin(name, args, span),
            },
            other => unreachable!("calling {other:?}"),
        }
    }

    fn eval_block(&mut self, b: &'a Block, env: &mut Env<'a>) -> R<'a, Value<'a>> {
        env.push();
        let mut last = Value::Unit;
        for s in &b.stmts {
            match self.eval_stmt(s, env) {
                Ok(v) => last = v,
                Err(c) => {
                    env.pop();
                    return Err(c);
                }
            }
        }
        env.pop();
        Ok(last)
    }

    fn eval_stmt(&mut self, s: &'a Stmt, env: &mut Env<'a>) -> R<'a, Value<'a>> {
        // Small frame for the common statements; see `eval_expr`.
        match s {
            Stmt::Expr(e) => self.eval_expr(e, env),
            Stmt::Let { name, value, .. } => {
                let v = self.eval_expr(value, env)?;
                env.declare(name, v);
                Ok(Value::Unit)
            }
            Stmt::Assign { target: Expr { kind: ExprKind::Var(n), .. }, value, op: None } => {
                let v = self.eval_expr(value, env)?;
                *env.get_mut(n) = v;
                Ok(Value::Unit)
            }
            _ => self.eval_stmt_slow(s, env),
        }
    }

    #[inline(never)]
    fn eval_stmt_slow(&mut self, s: &'a Stmt, env: &mut Env<'a>) -> R<'a, Value<'a>> {
        match s {
            Stmt::Let { name, value, .. } => {
                let v = self.eval_expr(value, env)?;
                env.declare(name, v);
            }
            Stmt::LetPat { pat, value, .. } => {
                let v = self.eval_expr(value, env)?;
                let mut binds = Vec::new();
                match_pat(pat, &v, &mut binds);
                for (n, val) in binds {
                    env.declare(n, val);
                }
            }
            Stmt::Assign { target, value, op: Some(op) } => {
                // `place op= value`: the place (with its index expressions)
                // is evaluated once, read, then written.
                let span = target.span.to(value.span);
                if let ExprKind::Var(n) = &target.kind {
                    let rhs = self.eval_expr(value, env)?;
                    // A text is taken out of the variable so `s += part` can
                    // append in place; an error here ends the function anyway.
                    let slot = env.get_mut(n);
                    let cur = if matches!(slot, Value::Str(_)) { std::mem::replace(slot, Value::Unit) } else { slot.clone() };
                    *env.get_mut(n) = self.binop(*op, cur, rhs, span)?;
                    return Ok(Value::Unit);
                }
                let mut path = Vec::new();
                let root = self.place_path(target, env, &mut path)?;
                let cur = get_path(env.get_mut(root), &path)?;
                let rhs = self.eval_expr(value, env)?;
                // A text leaves its place while it grows, so that it can be
                // appended to in place (unless the right side replaced it).
                if let Value::Str(t) = &cur {
                    if matches!(get_path(env.get_mut(root), &path), Ok(Value::Str(now)) if Rc::ptr_eq(&now, t)) {
                        set_path(env.get_mut(root), &path, Value::Unit)?;
                    }
                }
                let new = self.binop(*op, cur, rhs, span)?;
                COPY_AT.with(|c| c.set(target.span.start));
                set_path(env.get_mut(root), &path, new)?;
            }
            Stmt::Assign { target, value, op: None } => {
                let v = self.eval_expr(value, env)?;
                if let ExprKind::Var(n) = &target.kind {
                    *env.get_mut(n) = v;
                    return Ok(Value::Unit);
                }
                let mut path = Vec::new();
                let root = self.place_path(target, env, &mut path)?;
                COPY_AT.with(|c| c.set(target.span.start));
                set_path(env.get_mut(root), &path, v)?;
            }
            Stmt::Expr(e) => return self.eval_expr(e, env),
            Stmt::Return(v, _) => {
                let v = match v {
                    Some(e) => self.eval_expr(e, env)?,
                    None => Value::Unit,
                };
                return Err(Ctrl::Return(v));
            }
            Stmt::Break(_) => return Err(Ctrl::Break),
            Stmt::Continue(_) => return Err(Ctrl::Continue),
            Stmt::While { cond, body } => loop {
                self.tick(cond.span)?;
                if self.eval_expr(cond, env)? != Value::Bool(true) {
                    break;
                }
                match self.eval_block(body, env) {
                    Ok(_) | Err(Ctrl::Continue) => {}
                    Err(Ctrl::Break) => break,
                    Err(e) => return Err(e),
                }
            },
            Stmt::For { pat, iter, body } => {
                // `for i in range(a, b)` counts without building the list.
                let counted = match &iter.kind {
                    ExprKind::Call { name, args, .. }
                        if name == "range" && args.len() == 2 && !self.fns.contains_key("range") && env.get("range").is_none() =>
                    {
                        let from = self.eval_expr(&args[0].value, env)?;
                        let to = self.eval_expr(&args[1].value, env)?;
                        match (from, to) {
                            (Value::Int(a), Value::Int(b)) => Some((a, b)),
                            _ => unreachable!("checked range"),
                        }
                    }
                    _ => None,
                };
                let items = match counted {
                    Some(_) => Rc::new(Vec::new()),
                    None => match self.eval_expr(iter, env)? {
                        Value::List(items) => items,
                        other => unreachable!("for over {other:?}"),
                    },
                };
                let (mut next, end) = counted.unwrap_or((0, items.len() as i64));
                while next < end {
                    let item = if counted.is_some() { Value::Int(next) } else { items[next as usize].clone() };
                    let item = &item;
                    next += 1;
                    env.push();
                    match &pat.kind {
                        PatKind::Bind(var) => env.declare(var, item.clone()),
                        _ => {
                            let mut binds = Vec::new();
                            match_pat(pat, item, &mut binds);
                            for (n, val) in binds {
                                env.declare(n, val);
                            }
                        }
                    }
                    let r = match self.tick(iter.span) {
                        Ok(()) => self.eval_block(body, env),
                        Err(c) => Err(c),
                    };
                    env.pop();
                    match r {
                        Ok(_) | Err(Ctrl::Continue) => {}
                        Err(Ctrl::Break) => break,
                        Err(e) => return Err(e),
                    }
                }
            }
            Stmt::Assert(cond, _) => {
                if let Some(d) = self.check_assert(cond, env)? {
                    return Err(Ctrl::Err(Box::new(d)));
                }
            }
        }
        Ok(Value::Unit)
    }

    /// Evaluate an asserted condition; on failure describe the smallest
    /// failing part (`a && b` reports whichever side is false).
    fn check_assert(&mut self, cond: &'a Expr, env: &mut Env<'a>) -> R<'a, Option<Diag>> {
        let mut detail = None;
        let ok = match &cond.kind {
            ExprKind::Binary(BinOp::And, l, r) => {
                return Ok(match self.check_assert(l, env)? {
                    Some(d) => Some(d),
                    None => self.check_assert(r, env)?,
                });
            }
            ExprKind::Binary(op, l, r) if op.is_comparison() => {
                let lv = self.eval_expr(l, env)?;
                let rv = self.eval_expr(r, env)?;
                let mut text = format!("left:  {}\nright: {}", brief(&lv), brief(&rv));
                if let (Value::List(x), Value::List(y)) = (&lv, &rv) {
                    match x.iter().zip(y.iter()).position(|(p, q)| p != q) {
                        Some(i) => text += &format!("\nfirst difference at index {i}: {} vs {}", brief(&x[i]), brief(&y[i])),
                        None if x.len() != y.len() => text += &format!("\nlengths differ: {} vs {}", x.len(), y.len()),
                        None => {}
                    }
                }
                if let (Value::Str(x), Value::Str(y)) = (&lv, &rv) {
                    if let Some(i) = x.chars().zip(y.chars()).position(|(p, q)| p != q) {
                        text += &format!("\nfirst difference at character {i}");
                    }
                }
                detail = Some(text);
                self.binop(*op, lv, rv, cond.span)?
            }
            _ => self.eval_expr(cond, env)?,
        };
        if ok == Value::Bool(true) {
            return Ok(None);
        }
        let mut d = Diag::new("R0006", cond.span, format!("assertion failed: `{}`", self.text(cond.span)))
            .label("this is false");
        if let Some(h) = detail {
            d = d.help(h);
        }
        Ok(Some(d))
    }

    fn place_path(&mut self, e: &'a Expr, env: &mut Env<'a>, path: &mut Vec<Acc<'a>>) -> R<'a, &'a str> {
        match &e.kind {
            ExprKind::Var(n) => Ok(n),
            ExprKind::Field(b, name, _) => {
                let r = self.place_path(b, env, path)?;
                path.push(Acc::Field(name));
                Ok(r)
            }
            ExprKind::Index(b, i) => {
                let r = self.place_path(b, env, path)?;
                let v = self.eval_expr(i, env)?;
                path.push(Acc::Index(v, i.span));
                Ok(r)
            }
            _ => unreachable!("parser only allows places"),
        }
    }

    /// The hot path. Kept small on purpose: the general evaluator below has a
    /// large stack frame, and paying for it on every `a + b` made everything
    /// slow.
    fn eval_expr(&mut self, e: &'a Expr, env: &mut Env<'a>) -> R<'a, Value<'a>> {
        match &e.kind {
            ExprKind::Int(n) => Ok(Value::Int(*n)),
            ExprKind::Bool(b) => Ok(Value::Bool(*b)),
            ExprKind::Var(n) => match env.get(n) {
                Some(v) => Ok(v.clone()),
                None => self.global(n, e.span),
            },
            ExprKind::Binary(op, l, r) if !matches!(op, BinOp::And | BinOp::Or) => {
                let lv = self.eval_expr(l, env)?;
                let rv = self.eval_expr(r, env)?;
                if let (Value::Int(a), Value::Int(b)) = (&lv, &rv) {
                    let (a, b) = (*a, *b);
                    let fast = match op {
                        BinOp::Add => a.checked_add(b).map(Value::Int),
                        BinOp::Sub => a.checked_sub(b).map(Value::Int),
                        BinOp::Mul => a.checked_mul(b).map(Value::Int),
                        BinOp::Lt => Some(Value::Bool(a < b)),
                        BinOp::Le => Some(Value::Bool(a <= b)),
                        BinOp::Gt => Some(Value::Bool(a > b)),
                        BinOp::Ge => Some(Value::Bool(a >= b)),
                        BinOp::Eq => Some(Value::Bool(a == b)),
                        BinOp::Ne => Some(Value::Bool(a != b)),
                        _ => None,
                    };
                    if let Some(v) = fast {
                        return Ok(v);
                    }
                }
                self.binop(*op, lv, rv, e.span)
            }
            ExprKind::If(cond, then, Some(el)) => {
                if matches!(self.eval_expr(cond, env)?, Value::Bool(true)) {
                    self.eval_block(then, env)
                } else {
                    self.eval_expr(el, env)
                }
            }
            ExprKind::Block(b) => self.eval_block(b, env),
            ExprKind::Call { .. } => self.eval_call(e, env),
            _ => self.eval_slow(e, env),
        }
    }

    #[inline(never)]
    fn eval_call(&mut self, e: &'a Expr, env: &mut Env<'a>) -> R<'a, Value<'a>> {
        let ExprKind::Call { name, args, method, .. } = &e.kind else { unreachable!() };
                // `value.field(args)`: the function stored in a struct field.
                let by_field = *method
                    && !crate::check::BUILTINS.contains(&name.as_str())
                    && !self.fns.contains_key(name.as_str())
                    && !matches!(env.get(name), Some(Value::Closure(_) | Value::FnRef(_)));
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    let mut v = self.eval_expr(&a.value, env)?;
                    if by_field && vals.is_empty() {
                        // Keep the function only: holding the whole value
                        // during the call would make its fields shared.
                        let Value::Struct(sv) = &v else { unreachable!() };
                        let f = sv.fields.iter().find(|(k, _)| **k == **name).expect("checked field").1.clone();
                        v = f;
                    }
                    vals.push(v);
                }
                if by_field {
                    let rest = vals.split_off(1);
                    return self.call_value(&vals[0], rest, e.span);
                }
                let local = match env.get(name) {
                    Some(v @ (Value::Closure(_) | Value::FnRef(_))) => Some(v.clone()),
                    _ => None,
                };
                match local {
                    Some(f) => self.call_value(&f, vals, e.span),
                    None => match self.fns.get(name.as_str()).copied() {
                        Some(f) => self.call_fn(f, vals, e.span),
                        None => self.call_builtin(name, vals, e.span),
                    },
                }
    }

    #[inline(never)]
    fn eval_slow(&mut self, e: &'a Expr, env: &mut Env<'a>) -> R<'a, Value<'a>> {
        Ok(match &e.kind {
            ExprKind::Int(n) => Value::Int(*n),
            ExprKind::Float(f) => Value::Float(*f),
            ExprKind::Bool(b) => Value::Bool(*b),
            ExprKind::Str(segs) => {
                let mut s = String::new();
                for seg in segs {
                    match seg {
                        StrSeg::Lit(t) => s.push_str(t),
                        // `s = "{s}more"`: a text nobody else holds is extended.
                        StrSeg::Expr(x) if s.is_empty() => match self.eval_expr(x, env)? {
                            Value::Str(t) => s = Rc::try_unwrap(t).unwrap_or_else(|t| (*t).clone()),
                            v => s.push_str(&display(&v)),
                        },
                        StrSeg::Expr(x) => s.push_str(&display(&self.eval_expr(x, env)?)),
                    }
                    if s.len() > MAX_STR {
                        return Err(rt("R0002", e.span, format!("this text would be longer than {MAX_STR} bytes")));
                    }
                }
                Value::Str(Rc::new(s))
            }
            ExprKind::Var(n) => match env.get(n) {
                Some(v) => v.clone(),
                None => self.global(n, e.span)?,
            },
            ExprKind::Take(inner) => match {
                COPY_AT.with(|c| c.set(inner.span.start));
                place_mut(inner, env)
            } {
                // Last use of this variable or field: move the value out.
                Some(slot) => std::mem::replace(slot, Value::Unit),
                None => self.eval_expr(inner, env)?,
            },
            ExprKind::CallValue(f, args) => {
                let fv = self.eval_expr(f, env)?;
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval_expr(&a.value, env)?);
                }
                self.call_value(&fv, vals, e.span)?
            }
            ExprKind::Lambda { params, body, names } => {
                let mut captured: Vec<(&'a str, Value<'a>)> = Vec::new();
                for (n, v) in &env.vars {
                    if names.iter().any(|x| x == n) {
                        captured.push((n, v.clone()));
                    }
                }
                Value::Closure(Rc::new(Closure { params, body, env: captured, proto: vm::NO_PROTO }))
            }
            ExprKind::Ctor(n) if self.payload_variants.contains(n.as_str()) => Value::FnRef(n),
            ExprKind::Ctor(n) => variant(n, vec![]),
            ExprKind::CtorCall { args, base: Some(base), .. } => {
                // Struct update: the new field values first, then `base`
                // (moved when this is its last use), then overwrite.
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval_expr(&a.value, env)?);
                }
                let mut v = self.eval_expr(base, env)?;
                for (a, val) in args.iter().zip(vals) {
                    let fname = &a.name.as_ref().expect("checked named").0;
                    if let Value::Struct(sv) = &mut v {
                        let fs = &mut Rc::make_mut(sv).fields;
                        fs.iter_mut().find(|(k, _)| **k == **fname).expect("checked field").1 = val;
                    }
                }
                v
            }
            ExprKind::CtorCall { name, args, .. } => {
                if let Some(sd) = self.structs.get(name.as_str()).copied() {
                    let mut vals: Vec<(usize, Value<'a>)> = Vec::with_capacity(args.len());
                    for a in args {
                        let fname = &a.name.as_ref().expect("checked named").0;
                        let idx = sd.fields.iter().position(|(f, _, _)| f == fname).unwrap();
                        vals.push((idx, self.eval_expr(&a.value, env)?));
                    }
                    vals.sort_by_key(|(i, _)| *i);
                    let fields = vals
                        .into_iter()
                        .map(|(i, v)| (sd.fields[i].0.as_str(), v))
                        .collect();
                    struct_val(name.as_str(), fields)
                } else if name == "Map" {
                    Value::Map(Rc::new(BTreeMap::new()))
                } else {
                    let mut vals = Vec::with_capacity(args.len());
                    for a in args {
                        vals.push(self.eval_expr(&a.value, env)?);
                    }
                    variant(name, vals)
                }
            }
            ExprKind::Call { .. } => self.eval_call(e, env)?,
            ExprKind::Field(b, name, _) => match self.eval_expr(b, env)? {
                Value::Struct(sv) => {
                    sv.fields.iter().find(|(k, _)| **k == **name).expect("checked field").1.clone()
                }
                _ => unreachable!(),
            },
            ExprKind::Index(b, i) => {
                let base = self.eval_expr(b, env)?;
                let idx = self.eval_expr(i, env)?;
                match (base, idx) {
                    (Value::List(items), Value::Int(n)) => {
                        if n < 0 || n as usize >= items.len() {
                            return Err(index_err(n, items.len(), i.span));
                        }
                        items[n as usize].clone()
                    }
                    (Value::Map(m), k) => match m.get(&to_key(&k)) {
                        Some(v) => v.clone(),
                        None => return Err(key_err(&k, i.span)),
                    },
                    _ => unreachable!(),
                }
            }
            ExprKind::Unary(op, inner) => match (op, self.eval_expr(inner, env)?) {
                (UnOp::Not, Value::Bool(b)) => Value::Bool(!b),
                (UnOp::Neg, Value::Int(n)) => {
                    Value::Int(n.checked_neg().ok_or_else(|| rt("R0002", e.span, "integer overflow in negation"))?)
                }
                (UnOp::Neg, Value::Float(f)) => Value::Float(-f),
                _ => unreachable!(),
            },
            ExprKind::Binary(BinOp::And, l, r) => {
                if self.eval_expr(l, env)? == Value::Bool(true) {
                    self.eval_expr(r, env)?
                } else {
                    Value::Bool(false)
                }
            }
            ExprKind::Binary(BinOp::Or, l, r) => {
                if self.eval_expr(l, env)? == Value::Bool(true) {
                    Value::Bool(true)
                } else {
                    self.eval_expr(r, env)?
                }
            }
            ExprKind::Binary(op, l, r) => {
                let lv = self.eval_expr(l, env)?;
                let rv = self.eval_expr(r, env)?;
                self.binop(*op, lv, rv, e.span)?
            }
            ExprKind::If(cond, then, els) => {
                let yes = self.eval_expr(cond, env)? == Value::Bool(true);
                match els {
                    Some(el) if yes => self.eval_block(then, env)?,
                    Some(el) => self.eval_expr(el, env)?,
                    None => {
                        // Without `else` the value of the block is dropped.
                        if yes {
                            self.eval_block(then, env)?;
                        }
                        Value::Unit
                    }
                }
            }
            ExprKind::Match(scrut, arms) => {
                let v = self.eval_expr(scrut, env)?;
                for arm in arms {
                    let mut binds = Vec::new();
                    if match_pat(&arm.pat, &v, &mut binds) {
                        env.push();
                        for (n, val) in binds {
                            env.declare(n, val);
                        }
                        if let Some(g) = &arm.guard {
                            match self.eval_expr(g, env) {
                                Ok(Value::Bool(true)) => {}
                                Ok(_) => {
                                    env.pop();
                                    continue;
                                }
                                Err(c) => {
                                    env.pop();
                                    return Err(c);
                                }
                            }
                        }
                        // The arm owns what it bound: let go of the matched
                        // value, so a moved scrutinee's parts are not shared.
                        drop(v);
                        let r = self.eval_expr(&arm.body, env);
                        env.pop();
                        return r;
                    }
                }
                return Err(rt("R0010", e.span, "no arm of this `match` matched the value".to_string()));
            }
            ExprKind::Try(inner) => match self.eval_expr(inner, env)? {
                Value::Variant(v) if v.name == "Ok" || v.name == "Some" => v.fields[0].clone(),
                other => return Err(Ctrl::Return(other)),
            },
            ExprKind::List(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for it in items {
                    vals.push(self.eval_expr(it, env)?);
                }
                list_val(vals)
            }
            ExprKind::Tuple(items) => {
                if items.is_empty() {
                    return Ok(Value::Unit);
                }
                let mut vals = Vec::with_capacity(items.len());
                for it in items {
                    vals.push(self.eval_expr(it, env)?);
                }
                Value::Tuple(Rc::new(vals))
            }
            ExprKind::Block(b) => self.eval_block(b, env)?,
        })
    }

    #[inline(never)]
    fn binop(&mut self, op: BinOp, l: Value<'a>, r: Value<'a>, span: Span) -> R<'a, Value<'a>> {
        use Value::*;
        let overflow = || rt("R0002", span, format!("integer overflow in `{}`", op.symbol()));
        // The common cases first, without the general machinery below.
        if let (Int(a), Int(b)) = (&l, &r) {
            let (a, b) = (*a, *b);
            match op {
                BinOp::Lt => return Ok(Bool(a < b)),
                BinOp::Le => return Ok(Bool(a <= b)),
                BinOp::Gt => return Ok(Bool(a > b)),
                BinOp::Ge => return Ok(Bool(a >= b)),
                BinOp::Eq => return Ok(Bool(a == b)),
                BinOp::Ne => return Ok(Bool(a != b)),
                _ => {}
            }
        }
        Ok(match (op, l, r) {
            (BinOp::Eq, a, b) if self.limited() => Bool(self.equal(&a, &b, span)?),
            (BinOp::Ne, a, b) if self.limited() => Bool(!self.equal(&a, &b, span)?),
            (BinOp::Eq, a, b) => Bool(a == b),
            (BinOp::Ne, a, b) => Bool(a != b),
            (BinOp::Add, Int(a), Int(b)) => Int(a.checked_add(b).ok_or_else(overflow)?),
            (BinOp::Sub, Int(a), Int(b)) => Int(a.checked_sub(b).ok_or_else(overflow)?),
            (BinOp::Mul, Int(a), Int(b)) => Int(a.checked_mul(b).ok_or_else(overflow)?),
            (BinOp::Div | BinOp::Rem, Int(_), Int(0)) => {
                return Err(Ctrl::Err(Box::new(
                    Diag::new("R0001", span, "division by zero")
                        .help("check the divisor first, or state it as a contract: `requires b != 0`"),
                )))
            }
            (BinOp::Div, Int(a), Int(b)) => Int(a.checked_div(b).ok_or_else(overflow)?),
            (BinOp::Rem, Int(a), Int(b)) => Int(a.checked_rem(b).unwrap_or(0)),
            (BinOp::Add, Float(a), Float(b)) => Float(a + b),
            (BinOp::Sub, Float(a), Float(b)) => Float(a - b),
            (BinOp::Mul, Float(a), Float(b)) => Float(a * b),
            (BinOp::Div, Float(a), Float(b)) => Float(a / b),
            (BinOp::Rem, Float(a), Float(b)) => Float(a % b),
            (BinOp::Add, Str(a), Str(b)) => {
                if a.len() + b.len() > MAX_STR {
                    return Err(rt("R0002", span, format!("this text would be longer than {MAX_STR} bytes")));
                }
                // Appends in place when nothing else holds the left text.
                let mut a = a;
                match Rc::get_mut(&mut a) {
                    Some(text) => {
                        text.push_str(&b);
                        Str(a)
                    }
                    None => str_val(format!("{a}{b}")),
                }
            }
            (op, a, b) => match less(&a, &b).zip(less(&b, &a)) {
                Some((lt, gt)) => Bool(match op {
                    BinOp::Lt => lt,
                    BinOp::Gt => gt,
                    BinOp::Le => !gt && (lt || a == b),
                    BinOp::Ge => !lt && (gt || a == b),
                    _ => unreachable!(),
                }),
                None => unreachable!("bad operands for {op:?}: {a:?} {b:?}"),
            },
        })
    }

    /// The text of `v`, or R0002 when it would pass the size limit.
    fn shown(&mut self, v: &Value<'a>, span: Span) -> R<'a, String> {
        let text = display(v);
        if text.len() > MAX_STR {
            return Err(rt("R0002", span, format!("the text of this value would be longer than {MAX_STR} bytes")));
        }
        self.charge(text.len(), span)?;
        Ok(text)
    }

    /// `a == b`, counting the values looked at against `--max-steps`: two
    /// values with shared parts can be far larger than the memory they use.
    fn equal(&mut self, a: &Value<'a>, b: &Value<'a>, span: Span) -> R<'a, bool> {
        fn all<'a>(me: &mut Interp<'a>, x: &[Value<'a>], y: &[Value<'a>], span: Span) -> R<'a, bool> {
            if x.len() != y.len() {
                return Ok(false);
            }
            me.charge(16 * x.len(), span)?;
            for (p, q) in x.iter().zip(y) {
                if !me.equal(p, q, span)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        match (a, b) {
            (Value::List(x), Value::List(y)) | (Value::Tuple(x), Value::Tuple(y)) => all(self, x, y, span),
            (Value::Variant(x), Value::Variant(y)) => Ok(x.name == y.name && all(self, &x.fields, &y.fields, span)?),
            (Value::Struct(x), Value::Struct(y)) => {
                let (n, m, x, y) = (x.name, y.name, &x.fields, &y.fields);
                if n != m || x.len() != y.len() {
                    return Ok(false);
                }
                for ((_, p), (_, q)) in x.iter().zip(y.iter()) {
                    if !self.equal(p, q, span)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            _ => Ok(a == b),
        }
    }

    /// `n` items of work inside a built-in, against `--max-steps`.
    fn charge(&mut self, n: usize, span: Span) -> R<'a, ()> {
        if self.limited() {
            let cost = (n / 16) as u64;
            if cost > self.steps_left {
                self.steps_left = 0;
                return self.tick(span);
            }
            self.steps_left -= cost;
        }
        Ok(())
    }

    fn call_builtin(&mut self, name: &str, mut a: Vec<Value<'a>>, span: Span) -> R<'a, Value<'a>> {
        COPY_AT.with(|c| c.set(span.start));
        fn size(v: &Value) -> usize {
            match v {
                Value::Str(s) => s.len(),
                Value::List(l) => l.len(),
                _ => 0,
            }
        }
        if self.limited() {
            let work = match name {
                "range" => match (&a[0], &a[1]) {
                    (Value::Int(x), Value::Int(y)) => y.saturating_sub(*x).clamp(0, MAX_ITEMS) as usize,
                    _ => 0,
                },
                "concat" => size(&a[1]),
                // A collection someone else still holds is copied before the change.
                "push" | "pop" | "insert" | "remove" | "update" => match &a[0] {
                    Value::List(l) if Rc::strong_count(l) > 1 => l.len(),
                    Value::Map(m) if Rc::strong_count(m) > 1 => m.len(),
                    _ => 0,
                },
                n if HEAVY.contains(&n) => a.iter().map(size).sum(),
                _ => 0,
            };
            self.charge(work, span)?;
        }
        if matches!(name, "get" | "has" | "insert" | "remove" | "update")
            && matches!(a.first(), Some(Value::Map(_)))
            && !matches!(a.get(1), Some(Value::Int(_) | Value::Str(_) | Value::Bool(_)))
        {
            return Err(rt("R0010", span, "a `Map` key must be an `Int`, `Str` or `Bool` value"));
        }
        if name == "concat" && size(&a[0]) + size(&a[1]) > MAX_ITEMS as usize {
            return Err(rt("R0002", span, format!("`concat` would build a list of more than {MAX_ITEMS} items")));
        }
        if name == "replace" {
            // Worst case: every byte of the text is a match.
            let grow = size(&a[0]).saturating_mul(size(&a[2]).max(1)) / size(&a[1]).max(1);
            if grow > MAX_STR {
                return Err(rt("R0002", span, format!("`replace` could build a text longer than {MAX_STR} bytes")));
            }
        }
        fn s<'v>(v: &'v Value) -> &'v str {
            match v {
                Value::Str(s) => s,
                _ => unreachable!(),
            }
        }
        fn int(v: &Value) -> i64 {
            match v {
                Value::Int(n) => *n,
                _ => unreachable!(),
            }
        }
        fn float(v: &Value) -> f64 {
            match v {
                Value::Float(n) => *n,
                _ => unreachable!(),
            }
        }
        fn items<'v, 'a>(v: &'v Value<'a>) -> &'v Rc<Vec<Value<'a>>> {
            match v {
                Value::List(l) => l,
                _ => unreachable!(),
            }
        }
        fn strs<'a>(it: Vec<String>) -> Value<'a> {
            list_val(it.into_iter().map(str_val).collect())
        }
        Ok(match name {
            "eprint" => {
                let _ = std::io::stdout().flush();
                let _ = writeln!(std::io::stderr(), "{}", self.shown(&a[0], span)?);
                Value::Unit
            }
            "print" => {
                let text = self.shown(&a[0], span)?;
                if self.print_to_stderr {
                    let _ = writeln!(std::io::stderr(), "{text}");
                } else {
                    if writeln!(std::io::stdout(), "{text}").is_err() {
                        // Nobody is reading any more (`worm run x | head`): stop quietly.
                        std::process::exit(141);
                    }
                }
                Value::Unit
            }
            "read_line" => {
                // Bytes that are not UTF-8 become U+FFFD; they do not end the input.
                let mut raw = Vec::new();
                match std::io::BufRead::read_until(&mut std::io::stdin().lock(), b'\n', &mut raw) {
                    Ok(0) | Err(_) => variant("None", vec![]),
                    Ok(_) => variant("Some", vec![str_val(String::from_utf8_lossy(&raw).trim_end_matches(['\n', '\r']))]),
                }
            }
            "read_file" | "write_file" if !self.path_allowed(s(&a[0])) => {
                let root = self.fs_root.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                return Err(Ctrl::Err(Box::new(
                    Diag::new("R0013", span, format!("`{name}` on {:?} is outside the granted directory", s(&a[0])))
                        .label("not allowed")
                        .help(format!("this run may only touch files under `{root}` (`--allow fs:DIR`)")),
                )));
            }
            "read_file" => match std::fs::read_to_string(s(&a[0])) {
                Ok(text) => variant("Ok", vec![str_val(text)]),
                Err(e) => variant("Err", vec![str_val(format!("{}: {e}", s(&a[0])))]),
            },
            "write_file" => match std::fs::write(s(&a[0]), s(&a[1])) {
                Ok(()) => variant("Ok", vec![Value::Unit]),
                Err(e) => variant("Err", vec![str_val(format!("{}: {e}", s(&a[0])))]),
            },
            "args" => strs(self.args.clone()),
            "len" => Value::Int(match &a[0] {
                Value::List(v) => v.len() as i64,
                Value::Str(t) => t.chars().count() as i64,
                Value::Map(m) => m.len() as i64,
                _ => unreachable!(),
            }),
            "push" => {
                let v = a.pop().unwrap();
                let mut l = a.pop().unwrap();
                if let Value::List(items) = &mut l {
                    { let n = items.len(); cow(items, n) }.push(v);
                }
                l
            }
            "slice" => {
                let l = items(&a[0]);
                let (from, to) = (int(&a[1]), int(&a[2]));
                if from < 0 || to < from || to as usize > l.len() {
                    return Err(rt(
                        "R0003",
                        span,
                        format!("slice {from}..{to} is out of bounds for a list of length {}", l.len()),
                    ));
                }
                list_val(l[from as usize..to as usize].to_vec())
            }
            "reverse" => list_val(items(&a[0]).iter().rev().cloned().collect()),
            "concat" => {
                let tail = a.pop().unwrap();
                let mut l = a.pop().unwrap();
                if let Value::List(out) = &mut l {
                    // Extends in place when this is the only holder of the list.
                    { let n = out.len(); cow(out, n) }.extend(items(&tail).iter().cloned());
                }
                l
            }
            "range" => {
                let (from, to) = (int(&a[0]), int(&a[1]));
                if to.saturating_sub(from) > MAX_ITEMS {
                    return Err(Ctrl::Err(Box::new(
                        Diag::new("R0002", span, format!("`range({from}, {to})` would build a list of more than {MAX_ITEMS} items"))
                            .help("to count that far, use `for i in range(a, b)` directly, or a `while` loop"),
                    )));
                }
                list_val((from..to).map(Value::Int).collect())
            }
            "str" => str_val(self.shown(&a[0], span)?),
            "parse_int" => match s(&a[0]).trim().parse::<i64>() {
                Ok(n) => variant("Ok", vec![Value::Int(n)]),
                Err(_) => variant("Err", vec![str_val(format!("cannot parse {:?} as Int", s(&a[0])))]),
            },
            "parse_float" => match s(&a[0]).trim().parse::<f64>() {
                // Digits only: the words `inf` and `nan` are not numbers here.
                Ok(n) if n.is_finite() && !s(&a[0]).contains(['i', 'I', 'n', 'N']) => variant("Ok", vec![Value::Float(n)]),
                _ => variant("Err", vec![str_val(format!("cannot parse {:?} as Float", s(&a[0])))]),
            },
            "to_float" => Value::Float(int(&a[0]) as f64),
            "to_int" => {
                let f = float(&a[0]);
                // Every Float in [-2^63, 2^63) has an Int; 2^63 itself does not.
                if !(f >= -9223372036854775808.0 && f < 9223372036854775808.0) {
                    return Err(rt("R0002", span, format!("`to_int({})` does not fit in Int", fmt_float(f))));
                }
                Value::Int(f as i64)
            }
            "split" => {
                let (text, sep) = (s(&a[0]), s(&a[1]));
                if sep.is_empty() {
                    strs(text.chars().map(|c| c.to_string()).collect())
                } else {
                    strs(text.split(sep).map(|p| p.to_string()).collect())
                }
            }
            "join" => {
                let parts: Vec<&str> = items(&a[0]).iter().map(s).collect();
                str_val(parts.join(s(&a[1])))
            }
            "trim" => str_val(s(&a[0]).trim()),
            "trim_start" => str_val(s(&a[0]).trim_start()),
            "trim_end" => str_val(s(&a[0]).trim_end()),
            "repeat" => {
                let (text, n) = (s(&a[0]), int(&a[1]).max(0) as usize);
                if text.len().saturating_mul(n) > MAX_STR {
                    return Err(rt("R0002", span, format!("`repeat` would build a text longer than {MAX_STR} bytes")));
                }
                self.charge(text.len() * n, span)?;
                str_val(text.repeat(n))
            }
            "upper" => str_val(s(&a[0]).to_uppercase()),
            "lower" => str_val(s(&a[0]).to_lowercase()),
            "contains" => Value::Bool(s(&a[0]).contains(s(&a[1]))),
            "starts_with" => Value::Bool(s(&a[0]).starts_with(s(&a[1]))),
            "ends_with" => Value::Bool(s(&a[0]).ends_with(s(&a[1]))),
            "replace" => str_val(s(&a[0]).replace(s(&a[1]), s(&a[2]))),
            "substr" => {
                let chars: Vec<char> = s(&a[0]).chars().collect();
                let (from, to) = (int(&a[1]), int(&a[2]));
                if from < 0 || to < from || to as usize > chars.len() {
                    return Err(rt(
                        "R0003",
                        span,
                        format!("substr {from}..{to} is out of bounds for a string of length {}", chars.len()),
                    ));
                }
                str_val(chars[from as usize..to as usize].iter().collect::<String>())
            }
            "chars" => strs(s(&a[0]).chars().map(|c| c.to_string()).collect()),
            "unwrap_or" => match &a[0] {
                Value::Variant(v) if v.name == "Some" => v.fields[0].clone(),
                _ => a[1].clone(),
            },
            "is_some" | "is_ok" => Value::Bool(matches!(&a[0], Value::Variant(v) if v.name == "Some" || v.name == "Ok")),
            "is_none" | "is_err" => Value::Bool(matches!(&a[0], Value::Variant(v) if v.name == "None" || v.name == "Err")),
            "panic" => return Err(rt("R0007", span, format!("panic: {}", s(&a[0])))),
            "index_of" => match s(&a[0]).find(s(&a[1])) {
                // Position counted in characters, like `substr` and `len`.
                Some(byte) => variant("Some", vec![Value::Int(s(&a[0])[..byte].chars().count() as i64)]),
                None => variant("None", vec![]),
            },
            "ok" => match &a[0] {
                Value::Variant(v) if v.name == "Ok" => variant("Some", vec![v.fields[0].clone()]),
                _ => variant("None", vec![]),
            },
            "abs" => match &a[0] {
                Value::Float(f) => Value::Float(f.abs()),
                other => Value::Int(
                    int(other).checked_abs().ok_or_else(|| rt("R0002", span, "integer overflow in `abs`"))?,
                ),
            },
            "fmt_float" => {
                let digits = int(&a[1]).clamp(0, 30) as usize;
                str_val(format!("{:.*}", digits, float(&a[0])))
            }
            "pad_left" | "pad_right" => {
                let text = s(&a[0]);
                let fill = s(&a[2]).chars().next().unwrap_or(' ');
                if int(&a[1]) > MAX_ITEMS {
                    return Err(rt("R0002", span, format!("`{name}` width {} is larger than {MAX_ITEMS}", int(&a[1]))));
                }
                let missing = (int(&a[1]).max(0) as usize).saturating_sub(text.chars().count());
                let pad: String = std::iter::repeat(fill).take(missing).collect();
                if name == "pad_left" {
                    str_val(format!("{pad}{text}"))
                } else {
                    str_val(format!("{text}{pad}"))
                }
            }
            "min" | "max" if matches!((&a[0], &a[1]), (Value::Float(x), Value::Float(y)) if x.is_nan() || y.is_nan()) => {
                Value::Float(f64::NAN) // NaN in, NaN out, whichever side it is on
            }
            "min" => {
                if less(&a[1], &a[0]) == Some(true) {
                    a[1].clone()
                } else {
                    a[0].clone()
                }
            }
            "max" => {
                if less(&a[0], &a[1]) == Some(true) {
                    a[1].clone()
                } else {
                    a[0].clone()
                }
            }
            "sqrt" => Value::Float(float(&a[0]).sqrt()),
            "floor" => Value::Float(float(&a[0]).floor()),
            "round" => Value::Float(float(&a[0]).round()),
            "pow" => Value::Float(float(&a[0]).powf(float(&a[1]))),
            "map" => {
                let l = items(&a[0]).clone();
                let mut out = Vec::with_capacity(l.len());
                for x in l.iter() {
                    out.push(self.call1(&a[1], x.clone(), span)?);
                }
                list_val(out)
            }
            "filter" => {
                let l = items(&a[0]).clone();
                let mut out = Vec::new();
                for x in l.iter() {
                    if self.call1(&a[1], x.clone(), span)? == Value::Bool(true) {
                        out.push(x.clone());
                    }
                }
                list_val(out)
            }
            "fold" => {
                let l = items(&a[0]).clone();
                let mut acc = std::mem::replace(&mut a[1], Value::Unit);
                for x in l.iter() {
                    acc = self.call2(&a[2], acc, x.clone(), span)?;
                }
                acc
            }
            "any" | "all" => {
                let l = items(&a[0]).clone();
                let want = name == "any";
                let mut out = !want;
                for x in l.iter() {
                    if (self.call1(&a[1], x.clone(), span)? == Value::Bool(true)) == want {
                        out = want;
                        break;
                    }
                }
                Value::Bool(out)
            }
            "find" => {
                let l = items(&a[0]).clone();
                let mut out = variant("None", vec![]);
                for x in l.iter() {
                    if self.call1(&a[1], x.clone(), span)? == Value::Bool(true) {
                        out = variant("Some", vec![x.clone()]);
                        break;
                    }
                }
                out
            }
            "sort" => {
                let v = items(&a[0]).to_vec();
                list_val(merge_sort(v, &mut |x, y| Ok(sort_less(x, y)))?)
            }
            "sort_by" => {
                let v = items(&a[0]).to_vec();
                let f = a[1].clone();
                list_val(merge_sort(v, &mut |x, y| self.call2(&f, x.clone(), y.clone(), span).map(|v| v == Value::Bool(true)))?)
            }
            "get" => {
                let Value::Map(m) = &a[0] else { unreachable!() };
                match m.get(&to_key(&a[1])) {
                    Some(v) => variant("Some", vec![v.clone()]),
                    None => variant("None", vec![]),
                }
            }
            "has" => {
                let Value::Map(m) = &a[0] else { unreachable!() };
                Value::Bool(m.contains_key(&to_key(&a[1])))
            }
            "insert" => {
                let v = a.pop().unwrap();
                let k = to_key(&a.pop().unwrap());
                let mut m = a.pop().unwrap();
                if let Value::Map(map) = &mut m {
                    { let n = map.len(); cow(map, n) }.insert(k, v);
                }
                m
            }
            // The entry is taken out while `f` runs, so `f` can change it in place.
            "update" => {
                let f = a.pop().unwrap();
                let default = a.pop().unwrap();
                let k = to_key(&a.pop().unwrap());
                let mut m = a.pop().unwrap();
                if let Value::Map(map) = &mut m {
                    let n = map.len();
                    let map = cow(map, n);
                    let cur = map.remove(&k).unwrap_or(default);
                    let new = self.call1(&f, cur, span)?;
                    map.insert(k, new);
                }
                m
            }
            "remove" => {
                let k = to_key(&a.pop().unwrap());
                let mut m = a.pop().unwrap();
                if let Value::Map(map) = &mut m {
                    { let n = map.len(); cow(map, n) }.remove(&k);
                }
                m
            }
            "keys" => {
                let Value::Map(m) = &a[0] else { unreachable!() };
                list_val(m.keys().map(key_value).collect())
            }
            "values" => {
                let Value::Map(m) = &a[0] else { unreachable!() };
                list_val(m.values().cloned().collect())
            }
            "entries" => {
                let Value::Map(m) = &a[0] else { unreachable!() };
                list_val(m.iter().map(|(k, v)| Value::Tuple(Rc::new(vec![key_value(k), v.clone()]))).collect())
            }
            "first" => match items(&a[0]).first() {
                Some(v) => variant("Some", vec![v.clone()]),
                None => variant("None", vec![]),
            },
            "last" => match items(&a[0]).last() {
                Some(v) => variant("Some", vec![v.clone()]),
                None => variant("None", vec![]),
            },
            "pop" => {
                let mut l = a.pop().unwrap();
                if let Value::List(items) = &mut l {
                    if items.is_empty() {
                        return Err(Ctrl::Err(Box::new(
                            Diag::new("R0003", span, "`pop` on an empty list")
                                .help("check `len(list) > 0` first, or use `last(list)` which returns an Option"),
                        )));
                    }
                    { let n = items.len(); cow(items, n) }.pop();
                }
                l
            }
            "enumerate" => list_val(
                items(&a[0])
                    .iter()
                    .enumerate()
                    .map(|(i, v)| Value::Tuple(Rc::new(vec![Value::Int(i as i64), v.clone()])))
                    .collect(),
            ),
            "zip" => list_val(
                items(&a[0])
                    .iter()
                    .zip(items(&a[1]).iter())
                    .map(|(x, y)| Value::Tuple(Rc::new(vec![x.clone(), y.clone()])))
                    .collect(),
            ),
            "is_digit" => Value::Bool(!s(&a[0]).is_empty() && s(&a[0]).chars().all(|c| c.is_ascii_digit())),
            "is_alpha" => Value::Bool(!s(&a[0]).is_empty() && s(&a[0]).chars().all(|c| c.is_alphabetic())),
            "is_space" => Value::Bool(!s(&a[0]).is_empty() && s(&a[0]).chars().all(|c| c.is_whitespace())),
            "ord" => match s(&a[0]).chars().next() {
                Some(c) => Value::Int(c as i64),
                None => return Err(rt("R0003", span, "`ord` of an empty string")),
            },
            "chr" => match u32::try_from(int(&a[0])).ok().and_then(char::from_u32) {
                Some(c) => str_val(c.to_string()),
                None => return Err(rt("R0002", span, format!("{} is not a valid character code", int(&a[0])))),
            },
            "map_err" => match &a[0] {
                Value::Variant(v) if v.name == "Err" => {
                    let e = self.call_value(&a[1], vec![v.fields[0].clone()], span)?;
                    variant("Err", vec![e])
                }
                ok => ok.clone(),
            },
            "ok_or" => match &a[0] {
                Value::Variant(v) if v.name == "Some" => variant("Ok", vec![v.fields[0].clone()]),
                _ => variant("Err", vec![a[1].clone()]),
            },
            other => unreachable!("unknown builtin `{other}`"),
        })
    }
}

/// `a < b` for the orderable types; `None` for anything else.
fn less(a: &Value, b: &Value) -> Option<bool> {
    Some(match (a, b) {
        (Value::Int(x), Value::Int(y)) => x < y,
        (Value::Float(x), Value::Float(y)) => x < y,
        (Value::Str(x), Value::Str(y)) => x < y,
        _ => return None,
    })
}

/// Ordering used by `sort`: like `<`, but total, so a NaN cannot scramble
/// the result (NaN sorts after every other Float).
fn sort_less(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float(x), Value::Float(y)) => !x.is_nan() && (y.is_nan() || x < y),
        _ => less(a, b) == Some(true),
    }
}

/// Stable merge sort driven by a fallible "less than".
fn merge_sort<T: Clone, E>(v: Vec<T>, less: &mut impl FnMut(&T, &T) -> Result<bool, E>) -> Result<Vec<T>, E> {
    if v.len() <= 1 {
        return Ok(v);
    }
    let right = v[v.len() / 2..].to_vec();
    let mut left = v;
    left.truncate(left.len() / 2);
    let left = merge_sort(left, less)?;
    let right = merge_sort(right, less)?;
    let mut out = Vec::with_capacity(left.len() + right.len());
    let (mut i, mut j) = (0, 0);
    while i < left.len() && j < right.len() {
        if less(&right[j], &left[i])? {
            out.push(right[j].clone());
            j += 1;
        } else {
            out.push(left[i].clone());
            i += 1;
        }
    }
    out.extend_from_slice(&left[i..]);
    out.extend_from_slice(&right[j..]);
    Ok(out)
}

fn index_err<'a>(n: i64, len: usize, span: Span) -> Ctrl<'a> {
    Ctrl::Err(Box::new(
        Diag::new("R0003", span, format!("index {n} is out of bounds for a list of length {len}"))
            .help("valid indexes are 0 to len - 1; check with `i < len(list)` first"),
    ))
}

fn key_err<'a>(k: &Value, span: Span) -> Ctrl<'a> {
    Ctrl::Err(Box::new(
        Diag::new("R0010", span, format!("key {} is not in the map", brief(k)))
            .help("use `get(map, key)` to receive an Option, or check with `has(map, key)` first"),
    ))
}

/// Start recording copies of shared collections (`--copies`).
pub fn record_copies() {
    COPY_LOG.with(|l| *l.borrow_mut() = Some(Default::default()));
}

/// The recorded copies: (source offset, copies, elements), largest first.
pub fn copies() -> Vec<(usize, u64, u64)> {
    let mut v: Vec<(usize, u64, u64)> =
        COPY_LOG.with(|l| l.borrow().as_ref().map(|m| m.iter().map(|(k, (c, n))| (*k, *c, *n)).collect()).unwrap_or_default());
    v.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
    v
}

/// Unique access to a collection: copies it first when someone else holds it.
fn cow<T: Clone>(rc: &mut Rc<T>, len: usize) -> &mut T {
    if Rc::strong_count(rc) > 1 {
        COPY_LOG.with(|l| {
            if let Some(m) = l.borrow_mut().as_mut() {
                let e = m.entry(COPY_AT.with(|c| c.get())).or_insert((0, 0));
                e.0 += 1;
                e.1 += len as u64;
            }
        });
    }
    Rc::make_mut(rc)
}

/// The storage slot of a variable or (nested) struct field, if it exists.
fn place_mut<'e, 'a>(e: &Expr, env: &'e mut Env<'a>) -> Option<&'e mut Value<'a>> {
    match &e.kind {
        ExprKind::Var(n) => env.vars.iter_mut().rev().find(|(name, _)| *name == n.as_str()).map(|(_, v)| v),
        ExprKind::Field(b, name, _) => match place_mut(b, env)? {
            Value::Struct(sv) => {
                Rc::make_mut(sv).fields.iter_mut().find(|(k, _)| **k == **name).map(|(_, v)| v)
            }
            _ => None,
        },
        ExprKind::Index(b, i) => {
            // Only side-effect-free indexes reach here (see `same_place`).
            fn simple<'a>(e: &Expr, env: &Env<'a>) -> Option<Value<'a>> {
                Some(match &e.kind {
                    ExprKind::Int(n) => Value::Int(*n),
                    ExprKind::Str(segs) => str_val(plain_str(segs)?),
                    ExprKind::Var(n) => env.get(n)?.clone(),
                    // Integer arithmetic that cannot fail; anything else is
                    // left to the ordinary evaluation (and its errors).
                    ExprKind::Binary(op, a, b) => match (simple(a, env)?, simple(b, env)?) {
                        (Value::Int(x), Value::Int(y)) => Value::Int(match op {
                            BinOp::Add => x.checked_add(y)?,
                            BinOp::Sub => x.checked_sub(y)?,
                            BinOp::Mul => x.checked_mul(y)?,
                            BinOp::Div if y != 0 => x.checked_div(y)?,
                            BinOp::Rem if y != 0 => x.checked_rem(y)?,
                            _ => return None,
                        }),
                        _ => return None,
                    },
                    _ => return None,
                })
            }
            let idx = simple(i, env)?;
            match (place_mut(b, env)?, idx) {
                (Value::List(items), Value::Int(n)) if n >= 0 && (n as usize) < items.len() => {
                    { let len = items.len(); Some(&mut cow(items, len)[n as usize]) }
                }
                (Value::Map(m), k) => { let len = m.len(); cow(m, len).get_mut(&to_key(&k)) }
                _ => None,
            }
        }
        _ => None,
    }
}

fn get_path<'a>(slot: &Value<'a>, path: &[Acc<'a>]) -> R<'a, Value<'a>> {
    let Some(first) = path.first() else { return Ok(slot.clone()) };
    match (first, slot) {
        (Acc::Field(name), Value::Struct(sv)) => {
            get_path(&sv.fields.iter().find(|(k, _)| **k == **name).expect("checked field").1, &path[1..])
        }
        (Acc::Index(Value::Int(i), span), Value::List(items)) => {
            if *i < 0 || *i as usize >= items.len() {
                return Err(index_err(*i, items.len(), *span));
            }
            get_path(&items[*i as usize], &path[1..])
        }
        (Acc::Index(k, span), Value::Map(m)) => match m.get(&to_key(k)) {
            Some(inner) => get_path(inner, &path[1..]),
            None => Err(key_err(k, *span)),
        },
        _ => unreachable!("checked assignment target"),
    }
}

fn set_path<'a>(slot: &mut Value<'a>, path: &[Acc<'a>], val: Value<'a>) -> R<'a, ()> {
    let Some(first) = path.first() else {
        *slot = val;
        return Ok(());
    };
    match (first, slot) {
        (Acc::Field(name), Value::Struct(sv)) => {
            let fs = &mut Rc::make_mut(sv).fields;
            let f = fs.iter_mut().find(|(k, _)| **k == **name).expect("checked field");
            set_path(&mut f.1, &path[1..], val)
        }
        (Acc::Index(Value::Int(i), span), Value::List(items)) => {
            if *i < 0 || *i as usize >= items.len() {
                return Err(index_err(*i, items.len(), *span));
            }
            let len = items.len();
            let v = cow(items, len);
            set_path(&mut v[*i as usize], &path[1..], val)
        }
        (Acc::Index(k, span), Value::Map(m)) => {
            let len = m.len();
            let map = cow(m, len);
            let key = to_key(k);
            if path.len() == 1 {
                map.insert(key, val);
                return Ok(());
            }
            match map.get_mut(&key) {
                Some(inner) => set_path(inner, &path[1..], val),
                None => Err(key_err(k, *span)),
            }
        }
        _ => unreachable!("checked assignment target"),
    }
}

fn match_pat<'a>(p: &'a Pattern, v: &Value<'a>, binds: &mut Vec<(&'a str, Value<'a>)>) -> bool {
    match (&p.kind, v) {
        (PatKind::Wild, _) => true,
        (PatKind::Bind(n), _) => {
            binds.push((n, v.clone()));
            true
        }
        (PatKind::Int(a), Value::Int(b)) => a == b,
        (PatKind::Str(a), Value::Str(b)) => **a == **b,
        (PatKind::Bool(a), Value::Bool(b)) => a == b,
        (PatKind::Tuple(subs), Value::Tuple(fields)) => {
            subs.len() == fields.len() && subs.iter().zip(fields.iter()).all(|(sp, fv)| match_pat(sp, fv, binds))
        }
        (PatKind::Variant(name, subs), Value::Variant(vv)) => {
            let fields = &vv.fields;
            **name == *vv.name
                && subs.len() == fields.len()
                && subs.iter().zip(fields.iter()).all(|(sp, fv)| match_pat(sp, fv, binds))
        }
        _ => false,
    }
}
