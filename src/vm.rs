//! The fast backend: every function is compiled to register bytecode and
//! run by a small virtual machine. Variables live in numbered registers,
//! calls go straight to their function, loops and `match` are jumps.
//!
//! It shares values, built-ins, limits and error reporting with the
//! tree-walking interpreter (this is a child module of it), and it must
//! behave exactly like it: the tree walker stays as the reference
//! (`--tree`), and the two are compared on generated programs.

use super::*;
use std::collections::HashSet;

type Reg = u16;
/// `Closure::proto` of a closure made by the tree walker.
pub(super) const NO_PROTO: u32 = u32::MAX;
/// Stands for "the span of the call" until `vm_call` fills it in.
const NO_SPAN: Span = Span { start: usize::MAX, end: usize::MAX };
/// A function that would need more registers than this is not compiled
/// (the whole program then runs on the tree walker).
const MAX_REGS: usize = 60_000;

#[derive(Clone, Copy, Debug)]
enum Op {
    /// Copy a register (values are shared until changed).
    Move { dst: Reg, src: Reg },
    /// Move a value out, leaving `Unit`: the last use of a variable.
    Take { dst: Reg, src: Reg },
    LoadK { dst: Reg, k: u32 },
    /// The commonest arithmetic gets instructions of its own (`emit`
    /// picks them): one dispatch instead of two.
    AddI { dst: Reg, a: Reg, imm: i16, ta: bool },
    SubI { dst: Reg, a: Reg, imm: i16, ta: bool },
    RemI { dst: Reg, a: Reg, imm: i16, ta: bool },
    Add { dst: Reg, a: Reg, b: Reg, ta: bool, tb: bool },
    JmpLtINot { a: Reg, imm: i16, ta: bool, to: u32 },
    /// The back edge of `while`: one step of work, then jump.
    Loop { to: u32 },
    LoadInt { dst: Reg, v: i32 },
    LoadBool { dst: Reg, v: bool },
    LoadUnit { dst: Reg },
    /// Forget the values in `from..to` (a scope ended).
    Clear { from: Reg, to: Reg },
    /// A constant, by name.
    Global { dst: Reg, name: u32 },
    /// `ta` / `tb`: the operand is a temporary and may be consumed.
    Bin { op: BinOp, dst: Reg, a: Reg, b: Reg, ta: bool, tb: bool },
    BinI { op: BinOp, dst: Reg, a: Reg, imm: i16, ta: bool },
    Not { dst: Reg, src: Reg },
    Neg { dst: Reg, src: Reg },
    Jmp { to: u32 },
    JmpIfNot { cond: Reg, to: u32 },
    /// Jump unless `a op b`.
    JmpCmpNot { op: BinOp, a: Reg, b: Reg, ta: bool, tb: bool, to: u32 },
    JmpCmpINot { op: BinOp, a: Reg, imm: i16, ta: bool, to: u32 },
    /// Jump unless the register holds a function value.
    JmpIfNotFn { src: Reg, to: u32 },
    Tick,
    Call { dst: Reg, f: u32, first: Reg },
    CallValue { dst: Reg, f: Reg, first: Reg, n: u16 },
    CallBuiltin { dst: Reg, name: u32, first: Reg, n: u16 },
    CallField { dst: Reg, name: u32, first: Reg, n: u16 },
    MakeList { dst: Reg, first: Reg, n: u16 },
    MakeTuple { dst: Reg, first: Reg, n: u16 },
    MakeVariant { dst: Reg, name: u32, first: Reg, n: u16 },
    MakeStruct { dst: Reg, lit: u32, first: Reg },
    Update { dst: Reg, names: u32, first: Reg, base: Reg },
    NewMap { dst: Reg },
    Field { dst: Reg, src: Reg, name: u32, take: bool },
    /// `root[idx] = src` and `root.name = src` on a variable.
    SetIndex { root: Reg, idx: Reg, src: Reg, place: u32 },
    SetField { root: Reg, name: u32, src: Reg },
    /// The built-ins `len(x)` and `push(xs, x)`, arguments at `first`.
    Len { dst: Reg, first: Reg },
    Push { dst: Reg, first: Reg },
    Index { dst: Reg, a: Reg, b: Reg, ta: bool, tb: bool },
    Text { dst: Reg, tmpl: u32, first: Reg },
    Closure { dst: Reg, proto: u32 },
    TestInt { src: Reg, k: u32, to: u32 },
    TestStr { src: Reg, k: u32, to: u32 },
    TestBool { src: Reg, v: bool, to: u32 },
    TestVariant { src: Reg, name: u32, n: u16, to: u32 },
    /// Field `i` of a variant or tuple.
    Item { dst: Reg, src: Reg, i: u16 },
    MatchFail,
    /// `expr?`: on `Ok`/`Some` unwrap into `dst` and jump; otherwise fall
    /// through to the code that returns `src`.
    Try { dst: Reg, src: Reg, to: u32 },
    Ret { src: Reg },
    ForList { list: Reg, idx: Reg, dst: Reg, to: u32 },
    ForRange { cur: Reg, end: Reg, dst: Reg, to: u32 },
    /// Move a field or element out of its variable; when that is not
    /// possible, fall through to the code that reads it normally.
    TakePath { dst: Reg, place: u32, to: u32 },
    GetPath { dst: Reg, place: u32 },
    SetPath { place: u32, src: Reg },
    SetPathOp { place: u32, op: BinOp, cur: Reg, rhs: Reg },
    Require { src: Reg, i: u16 },
    Ensure { src: Reg, i: u16, result: Reg },
    Assert { src: Reg },
    AssertCmp { op: BinOp, a: Reg, b: Reg },
}

/// An index that can be computed without running code (see `place_mut`).
enum Idx<'a> {
    Int(i64),
    Str(Value<'a>),
    Reg(Reg),
    Bin(BinOp, Box<Idx<'a>>, Box<Idx<'a>>),
}

enum Step<'a> {
    Field(&'a str),
    Index(Idx<'a>),
}

struct TakePlace<'a> {
    root: Reg,
    steps: Vec<Step<'a>>,
    at: usize,
}

enum PStep<'a> {
    Field(&'a str),
    Index(Reg, Span),
}

struct Place<'a> {
    root: Reg,
    steps: Vec<PStep<'a>>,
    at: usize,
}

struct StructLit<'a> {
    name: &'a str,
    fields: Vec<&'a str>,
    /// For each field, in declaration order: which argument holds it.
    order: Vec<u16>,
}

enum Seg<'a> {
    Lit(&'a str),
    Expr,
}

struct Proto<'a> {
    func: u32,
    caps: Vec<(&'a str, Reg)>,
    params: &'a [LambdaParam],
    body: &'a Expr,
}

struct Func<'a> {
    name: &'a str,
    name_span: Span,
    /// Named functions appear in error traces; lambdas and tests do not.
    traced: bool,
    code: Vec<Op>,
    spans: Vec<Span>,
    nregs: usize,
    decl: Option<&'a FnDecl>,
}

pub struct Code<'a> {
    funcs: Vec<Func<'a>>,
    consts: Vec<Value<'a>>,
    names: Vec<&'a str>,
    lits: Vec<StructLit<'a>>,
    updates: Vec<Vec<&'a str>>,
    tmpls: Vec<Vec<Seg<'a>>>,
    takes: Vec<TakePlace<'a>>,
    places: Vec<Place<'a>>,
    protos: Vec<Proto<'a>>,
    fn_ids: HashMap<&'a str, u32, FastHash>,
    tests: HashMap<usize, u32>,
}

// ---------------------------------------------------------------- compiler

struct Cx<'a> {
    code: Code<'a>,
    name_ids: HashMap<&'a str, u32, FastHash>,
    consts: HashSet<&'a str>,
    structs: HashMap<&'a str, &'a StructDecl>,
    payload: HashSet<&'a str>,
    fail: bool,
}

struct Loop {
    breaks: Vec<usize>,
    head: u32,
    base: usize,
}

struct Fc<'a, 'c> {
    cx: &'c mut Cx<'a>,
    code: Vec<Op>,
    spans: Vec<Span>,
    scope: Vec<(&'a str, Reg)>,
    top: usize,
    high: usize,
    loops: Vec<Loop>,
    /// Functions with `ensures` or a `Unit` result leave through one exit.
    ret: Option<Reg>,
    exits: Vec<usize>,
    span: Span,
}

/// Could evaluating `e` change a local variable? (By assigning to it, or
/// by moving its value out at a last use.)
fn may_assign(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::If(..) | ExprKind::Match(..) | ExprKind::Block(_) | ExprKind::Take(_) => true,
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Var(_) | ExprKind::Ctor(_) | ExprKind::Lambda { .. } => false,
        ExprKind::Str(segs) => segs.iter().any(|s| matches!(s, StrSeg::Expr(x) if may_assign(x))),
        ExprKind::Call { args, .. } => args.iter().any(|a| may_assign(&a.value)),
        ExprKind::CallValue(f, args) => may_assign(f) || args.iter().any(|a| may_assign(&a.value)),
        ExprKind::CtorCall { args, base, .. } => args.iter().any(|a| may_assign(&a.value)) || base.as_ref().is_some_and(|b| may_assign(b)),
        ExprKind::Field(x, _, _) | ExprKind::Unary(_, x) | ExprKind::Try(x) => may_assign(x),
        ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => may_assign(a) || may_assign(b),
        ExprKind::List(xs) | ExprKind::Tuple(xs) => xs.iter().any(may_assign),
    }
}

fn pat_binds<'a>(p: &'a Pattern, out: &mut Vec<&'a str>) {
    match &p.kind {
        PatKind::Bind(n) if n != "_" => out.push(n),
        PatKind::Variant(_, subs) | PatKind::Tuple(subs) => subs.iter().for_each(|s| pat_binds(s, out)),
        _ => {}
    }
}

impl<'a> Cx<'a> {
    fn name(&mut self, n: &'a str) -> u32 {
        if let Some(i) = self.name_ids.get(n) {
            return *i;
        }
        let i = self.code.names.len() as u32;
        self.code.names.push(n);
        self.name_ids.insert(n, i);
        i
    }
    fn konst(&mut self, v: Value<'a>) -> u32 {
        self.code.consts.push(v);
        (self.code.consts.len() - 1) as u32
    }
}

impl<'a, 'c> Fc<'a, 'c> {
    fn new(cx: &'c mut Cx<'a>) -> Self {
        Fc { cx, code: Vec::new(), spans: Vec::new(), scope: Vec::new(), top: 0, high: 0, loops: Vec::new(), ret: None, exits: Vec::new(), span: Span::new(0, 0) }
    }

    fn emit(&mut self, op: Op) -> usize {
        let op = match op {
            Op::BinI { op: BinOp::Add, dst, a, imm, ta } => Op::AddI { dst, a, imm, ta },
            Op::BinI { op: BinOp::Sub, dst, a, imm, ta } => Op::SubI { dst, a, imm, ta },
            Op::BinI { op: BinOp::Rem, dst, a, imm, ta } if imm > 0 => Op::RemI { dst, a, imm, ta },
            Op::Bin { op: BinOp::Add, dst, a, b, ta, tb } => Op::Add { dst, a, b, ta, tb },
            Op::JmpCmpINot { op: BinOp::Lt, a, imm, ta, to } => Op::JmpLtINot { a, imm, ta, to },
            op => op,
        };
        self.code.push(op);
        self.spans.push(self.span);
        self.code.len() - 1
    }

    fn here(&self) -> u32 {
        self.code.len() as u32
    }

    /// Point the jump at `at` to the next instruction.
    fn land(&mut self, at: usize) {
        let here = self.here();
        match &mut self.code[at] {
            Op::Jmp { to }
            | Op::JmpIfNot { to, .. }
            | Op::JmpCmpNot { to, .. }
            | Op::JmpCmpINot { to, .. }
            | Op::JmpLtINot { to, .. }
            | Op::JmpIfNotFn { to, .. }
            | Op::TestInt { to, .. }
            | Op::TestStr { to, .. }
            | Op::TestBool { to, .. }
            | Op::TestVariant { to, .. }
            | Op::Try { to, .. }
            | Op::ForList { to, .. }
            | Op::ForRange { to, .. }
            | Op::TakePath { to, .. } => *to = here,
            other => unreachable!("not a jump: {other:?}"),
        }
    }

    fn alloc(&mut self) -> Reg {
        let r = self.top;
        self.top += 1;
        if self.top > self.high {
            self.high = self.top;
        }
        if r >= MAX_REGS {
            self.cx.fail = true;
            return 0;
        }
        r as Reg
    }

    fn count(&mut self, n: usize) -> u16 {
        if n > u16::MAX as usize {
            self.cx.fail = true;
        }
        n as u16
    }

    fn lookup(&self, n: &str) -> Option<Reg> {
        self.scope.iter().rev().find(|(k, _)| *k == n).map(|x| x.1)
    }

    /// The value of `e` in a fresh temporary that this code owns.
    fn arg(&mut self, e: &'a Expr) -> Reg {
        let t = self.alloc();
        self.expr_to(e, t);
        t
    }

    /// The value of `e` for reading: a variable's own register when
    /// nothing evaluated later can change it, a temporary otherwise.
    fn operand(&mut self, e: &'a Expr, later_assigns: bool) -> (Reg, bool) {
        if let ExprKind::Var(n) = &e.kind {
            if !later_assigns {
                if let Some(r) = self.lookup(n) {
                    return (r, false);
                }
            }
        }
        (self.arg(e), true)
    }

    fn small_int(e: &Expr) -> Option<i16> {
        match &e.kind {
            ExprKind::Int(n) => i16::try_from(*n).ok(),
            _ => None,
        }
    }

    /// Jump (to be landed later) taken when `cond` is not true.
    fn jump_unless(&mut self, cond: &'a Expr) -> usize {
        let mark = self.top;
        let at = match &cond.kind {
            ExprKind::Binary(op, l, r) if op.is_comparison() => {
                if let Some(imm) = Self::small_int(r) {
                    let (a, ta) = self.operand(l, false);
                    self.span = cond.span;
                    self.emit(Op::JmpCmpINot { op: *op, a, imm, ta, to: 0 })
                } else {
                    let (a, ta) = self.operand(l, may_assign(r));
                    let (b, tb) = self.operand(r, false);
                    self.span = cond.span;
                    self.emit(Op::JmpCmpNot { op: *op, a, b, ta, tb, to: 0 })
                }
            }
            _ => {
                let (c, _) = self.operand(cond, false);
                self.emit(Op::JmpIfNot { cond: c, to: 0 })
            }
        };
        self.top = mark;
        at
    }

    fn expr_opt(&mut self, e: &'a Expr, dst: Option<Reg>) {
        match (&e.kind, dst) {
            (_, Some(d)) => self.expr_to(e, d),
            (ExprKind::If(c, t, el), None) => self.if_to(c, t, el.as_deref(), None),
            (ExprKind::Block(b), None) => self.block_to(b, None, true),
            (ExprKind::Match(s, arms), None) => self.match_to(e, s, arms, None),
            (_, None) => {
                let mark = self.top;
                let t = self.alloc();
                self.expr_to(e, t);
                self.top = mark;
            }
        }
    }

    /// Compile `e` so that its value ends up in `dst`. `dst` is written
    /// only by the last instruction of each path, never used as scratch:
    /// `x = <something that reads x>` relies on it.
    fn expr_to(&mut self, e: &'a Expr, dst: Reg) {
        let sp = e.span;
        self.span = sp;
        match &e.kind {
            ExprKind::Int(n) => match i32::try_from(*n) {
                Ok(v) => {
                    self.emit(Op::LoadInt { dst, v });
                }
                Err(_) => {
                    let k = self.cx.konst(Value::Int(*n));
                    self.emit(Op::LoadK { dst, k });
                }
            },
            ExprKind::Float(f) => {
                let k = self.cx.konst(Value::Float(*f));
                self.emit(Op::LoadK { dst, k });
            }
            ExprKind::Bool(v) => {
                self.emit(Op::LoadBool { dst, v: *v });
            }
            ExprKind::Str(segs) => {
                if segs.iter().all(|s| matches!(s, StrSeg::Lit(_))) {
                    let text: String = segs.iter().map(|s| if let StrSeg::Lit(t) = s { t.as_str() } else { "" }).collect();
                    let k = self.cx.konst(str_val(text));
                    self.emit(Op::LoadK { dst, k });
                    return;
                }
                let mark = self.top;
                let first = self.top;
                let mut tmpl = Vec::new();
                for s in segs {
                    match s {
                        StrSeg::Lit(t) => tmpl.push(Seg::Lit(t.as_str())),
                        StrSeg::Expr(x) => {
                            self.arg(x);
                            tmpl.push(Seg::Expr);
                        }
                    }
                }
                self.cx.code.tmpls.push(tmpl);
                let tmpl = (self.cx.code.tmpls.len() - 1) as u32;
                self.span = sp;
                self.emit(Op::Text { dst, tmpl, first: first as Reg });
                self.top = mark;
            }
            ExprKind::Var(n) => match self.lookup(n) {
                Some(src) => {
                    if src != dst {
                        self.emit(Op::Move { dst, src });
                    }
                }
                None if self.cx.consts.contains(n.as_str()) => {
                    let name = self.cx.name(n);
                    self.emit(Op::Global { dst, name });
                }
                None => {
                    let k = self.cx.konst(Value::FnRef(n));
                    self.emit(Op::LoadK { dst, k });
                }
            },
            ExprKind::Ctor(n) => {
                let v = if self.cx.payload.contains(n.as_str()) {
                    Value::FnRef(n)
                } else {
                    let i = self.cx.name(n);
                    variant(self.cx.code.names[i as usize], [])
                };
                let k = self.cx.konst(v);
                self.emit(Op::LoadK { dst, k });
            }
            ExprKind::Call { .. } => self.call_to(e, dst),
            ExprKind::CallValue(f, args) => {
                let mark = self.top;
                let fr = self.arg(f);
                let first = self.top;
                for a in args {
                    self.arg(&a.value);
                }
                let n = self.count(args.len());
                self.span = sp;
                self.emit(Op::CallValue { dst, f: fr, first: first as Reg, n });
                self.emit(Op::Clear { from: fr, to: fr + 1 });
                self.top = mark;
            }
            ExprKind::CtorCall { args, base: Some(base), .. } => {
                let mark = self.top;
                let first = self.top;
                let mut names = Vec::new();
                for a in args {
                    self.arg(&a.value);
                    names.push(a.name.as_ref().expect("checked named").0.as_str());
                }
                let b = self.arg(base);
                self.cx.code.updates.push(names);
                let names = (self.cx.code.updates.len() - 1) as u32;
                self.span = sp;
                self.emit(Op::Update { dst, names, first: first as Reg, base: b });
                self.top = mark;
            }
            ExprKind::CtorCall { name, args, .. } => {
                let mark = self.top;
                let first = self.top;
                if let Some(sd) = self.cx.structs.get(name.as_str()).copied() {
                    let mut order = vec![0u16; sd.fields.len()];
                    for (ai, a) in args.iter().enumerate() {
                        let fname = &a.name.as_ref().expect("checked named").0;
                        let idx = sd.fields.iter().position(|(f, _, _)| f == fname).expect("checked field");
                        order[idx] = self.count(ai);
                        self.arg(&a.value);
                    }
                    if args.len() != sd.fields.len() {
                        self.cx.fail = true; // not a checked program
                    }
                    // The one shared spelling of each name: a field is then
                    // found by comparing addresses.
                    let fields = sd.fields.iter().map(|(f, _, _)| { let i = self.cx.name(f); self.cx.code.names[i as usize] }).collect();
                    self.cx.code.lits.push(StructLit { name: name.as_str(), fields, order });
                    let lit = (self.cx.code.lits.len() - 1) as u32;
                    self.span = sp;
                    self.emit(Op::MakeStruct { dst, lit, first: first as Reg });
                } else if name == "Map" {
                    self.emit(Op::NewMap { dst });
                } else {
                    for a in args {
                        self.arg(&a.value);
                    }
                    let n = self.count(args.len());
                    let name = self.cx.name(name);
                    self.span = sp;
                    self.emit(Op::MakeVariant { dst, name, first: first as Reg, n });
                }
                self.top = mark;
            }
            ExprKind::Take(inner) => self.take_to(inner, dst),
            ExprKind::Field(b, name, _) => {
                let mark = self.top;
                let (src, take) = self.operand(b, false);
                let name = self.cx.name(name);
                self.span = sp;
                self.emit(Op::Field { dst, src, name, take });
                self.top = mark;
            }
            ExprKind::Index(b, i) => {
                let mark = self.top;
                let (a, ta) = self.operand(b, may_assign(i));
                let (ib, tb) = self.operand(i, false);
                self.span = i.span;
                self.emit(Op::Index { dst, a, b: ib, ta, tb });
                self.top = mark;
            }
            ExprKind::Unary(op, inner) => {
                let mark = self.top;
                let (src, _) = self.operand(inner, false);
                self.span = sp;
                self.emit(match op {
                    UnOp::Not => Op::Not { dst, src },
                    UnOp::Neg => Op::Neg { dst, src },
                });
                self.top = mark;
            }
            ExprKind::Binary(op @ (BinOp::And | BinOp::Or), l, r) => {
                // `dst` is written only after the left side decided.
                let mark = self.top;
                let (c, _) = self.operand(l, false);
                let skip = self.emit(Op::JmpIfNot { cond: c, to: 0 });
                self.top = mark;
                if *op == BinOp::And {
                    self.expr_to(r, dst);
                    let end = self.emit(Op::Jmp { to: 0 });
                    self.land(skip);
                    self.emit(Op::LoadBool { dst, v: false });
                    self.land(end);
                } else {
                    self.emit(Op::LoadBool { dst, v: true });
                    let end = self.emit(Op::Jmp { to: 0 });
                    self.land(skip);
                    self.expr_to(r, dst);
                    self.land(end);
                }
            }
            ExprKind::Binary(op, l, r) => {
                let mark = self.top;
                if let Some(imm) = Self::small_int(r) {
                    let (a, ta) = self.operand(l, false);
                    self.span = sp;
                    self.emit(Op::BinI { op: *op, dst, a, imm, ta });
                } else {
                    let (a, ta) = self.operand(l, may_assign(r));
                    let (b, tb) = self.operand(r, false);
                    self.span = sp;
                    self.emit(Op::Bin { op: *op, dst, a, b, ta, tb });
                }
                self.top = mark;
            }
            ExprKind::If(c, t, el) => self.if_to(c, t, el.as_deref(), Some(dst)),
            ExprKind::Match(s, arms) => self.match_to(e, s, arms, Some(dst)),
            ExprKind::Try(inner) => {
                let mark = self.top;
                let src = self.arg(inner);
                let ok = self.emit(Op::Try { dst, src, to: 0 });
                self.return_reg(src);
                self.land(ok);
                self.top = mark;
            }
            ExprKind::List(items) | ExprKind::Tuple(items) => {
                if items.is_empty() && matches!(e.kind, ExprKind::Tuple(_)) {
                    self.emit(Op::LoadUnit { dst });
                    return;
                }
                let mark = self.top;
                let first = self.top as Reg;
                for it in items {
                    self.arg(it);
                }
                let n = self.count(items.len());
                self.span = sp;
                self.emit(if matches!(e.kind, ExprKind::List(_)) { Op::MakeList { dst, first, n } } else { Op::MakeTuple { dst, first, n } });
                self.top = mark;
            }
            ExprKind::Block(b) => self.block_to(b, Some(dst), true),
            ExprKind::Lambda { params, body, names } => {
                let mut caps: Vec<(&'a str, Reg)> = Vec::new();
                for n in names {
                    if let Some(r) = self.lookup(n) {
                        if !caps.iter().any(|(k, _)| *k == n.as_str()) {
                            caps.push((n.as_str(), r));
                        }
                    }
                }
                let func = {
                    let mut fc = Fc::new(&mut *self.cx);
                    // Parameters come first in the frame, captured values
                    // after them; a parameter hides a captured name.
                    let np = params.len();
                    for (i, (n, _)) in caps.iter().enumerate() {
                        fc.scope.push((n, (np + i) as Reg));
                    }
                    for p in params.iter() {
                        let r = fc.alloc();
                        fc.scope.push((p.name.as_str(), r));
                    }
                    for _ in &caps {
                        fc.alloc();
                    }
                    let out = fc.alloc();
                    fc.expr_to(body, out);
                    fc.emit(Op::Ret { src: out });
                    let f = Func { name: "", name_span: sp, traced: false, code: fc.code, spans: fc.spans, nregs: fc.high, decl: None };
                    self.cx.code.funcs.push(f);
                    (self.cx.code.funcs.len() - 1) as u32
                };
                self.cx.code.protos.push(Proto { func, caps, params, body });
                let proto = (self.cx.code.protos.len() - 1) as u32;
                self.span = sp;
                self.emit(Op::Closure { dst, proto });
            }
        }
    }

    fn if_to(&mut self, cond: &'a Expr, then: &'a Block, els: Option<&'a Expr>, dst: Option<Reg>) {
        let skip = self.jump_unless(cond);
        match els {
            Some(el) => {
                self.block_to(then, dst, true);
                let end = self.emit(Op::Jmp { to: 0 });
                self.land(skip);
                self.expr_opt(el, dst);
                self.land(end);
            }
            None => {
                // Without `else` the value of the block is dropped.
                self.block_to(then, None, true);
                self.land(skip);
                if let Some(dst) = dst {
                    self.emit(Op::LoadUnit { dst });
                }
            }
        }
    }

    fn block_to(&mut self, b: &'a Block, dst: Option<Reg>, clear: bool) {
        let base = self.top;
        let scope = self.scope.len();
        let outer_high = self.high;
        self.high = self.top;
        let mut valued = false;
        for (i, s) in b.stmts.iter().enumerate() {
            match s {
                Stmt::Expr(e) if i + 1 == b.stmts.len() => {
                    self.expr_opt(e, dst);
                    valued = true;
                }
                _ => self.stmt(s),
            }
        }
        if let (false, Some(dst)) = (valued, dst) {
            self.emit(Op::LoadUnit { dst });
        }
        if clear && self.scope.len() > scope {
            self.emit(Op::Clear { from: base as Reg, to: self.high as Reg });
        }
        self.high = self.high.max(outer_high);
        self.scope.truncate(scope);
        self.top = base;
    }

    /// Registers for the names a pattern binds; `bind` fills them.
    fn alloc_binds(&mut self, p: &'a Pattern) -> Vec<(&'a str, Reg)> {
        let mut names = Vec::new();
        pat_binds(p, &mut names);
        names.into_iter().map(|n| (n, self.alloc())).collect()
    }

    /// Test `src` against `p` and fill the bound registers; jumps that
    /// leave when it does not match are collected in `fails`.
    fn pattern(&mut self, p: &'a Pattern, src: Reg, binds: &[(&'a str, Reg)], fails: &mut Vec<usize>) {
        let reg_of = |n: &str| binds.iter().find(|(k, _)| *k == n).expect("bound name").1;
        match &p.kind {
            PatKind::Wild => {}
            PatKind::Bind(n) if n == "_" => {}
            PatKind::Bind(n) => {
                self.emit(Op::Move { dst: reg_of(n), src });
            }
            PatKind::Int(v) => {
                let k = self.cx.konst(Value::Int(*v));
                fails.push(self.emit(Op::TestInt { src, k, to: 0 }));
            }
            PatKind::Str(s) => {
                let k = self.cx.konst(str_val(s.clone()));
                fails.push(self.emit(Op::TestStr { src, k, to: 0 }));
            }
            PatKind::Bool(v) => fails.push(self.emit(Op::TestBool { src, v: *v, to: 0 })),
            PatKind::Variant(_, subs) | PatKind::Tuple(subs) => {
                if let PatKind::Variant(name, _) = &p.kind {
                    let name = self.cx.name(name);
                    let n = self.count(subs.len());
                    fails.push(self.emit(Op::TestVariant { src, name, n, to: 0 }));
                }
                for (i, sub) in subs.iter().enumerate() {
                    let i = self.count(i);
                    match &sub.kind {
                        PatKind::Wild => {}
                        PatKind::Bind(n) if n == "_" => {}
                        PatKind::Bind(n) => {
                            self.emit(Op::Item { dst: reg_of(n), src, i });
                        }
                        _ => {
                            let t = self.alloc();
                            self.emit(Op::Item { dst: t, src, i });
                            self.pattern(sub, t, binds, fails);
                        }
                    }
                }
            }
        }
    }

    fn match_to(&mut self, e: &'a Expr, scrut: &'a Expr, arms: &'a [Arm], dst: Option<Reg>) {
        let base = self.top;
        let outer_high = self.high;
        self.high = self.top;
        let s = self.arg(scrut);
        let mut ends = Vec::new();
        // Registers an earlier arm may have filled before it failed.
        let mut dirty = self.top;
        let mut total_high = self.high;
        for arm in arms {
            let scope = self.scope.len();
            let top0 = self.top;
            let binds = self.alloc_binds(&arm.pat);
            let bind_end = self.top;
            let mut fails = Vec::new();
            self.span = arm.pat.span;
            self.high = self.top;
            let start = self.code.len();
            self.pattern(&arm.pat, s, &binds, &mut fails);
            self.scope.extend(binds.iter().copied());
            if let Some(g) = &arm.guard {
                fails.push(self.jump_unless(g));
            }
            // Can this arm fail after it wrote a register?
            let mut wrote = false;
            let mut fails_late = false;
            for op in &self.code[start..] {
                match op {
                    Op::TestInt { .. } | Op::TestStr { .. } | Op::TestBool { .. } | Op::TestVariant { .. } => fails_late |= wrote,
                    _ => wrote = true,
                }
            }
            fails_late |= arm.guard.is_some();
            // The arm owns what it bound: let go of the matched value and
            // of the parts looked at on the way, so nothing stays shared.
            let used = self.high.max(dirty);
            if used > bind_end {
                self.emit(Op::Clear { from: bind_end as Reg, to: used as Reg });
            }
            self.emit(Op::Clear { from: s, to: s + 1 });
            if fails_late {
                dirty = dirty.max(self.high);
            }
            self.top = bind_end;
            self.expr_opt(&arm.body, dst);
            if bind_end > top0 {
                self.emit(Op::Clear { from: top0 as Reg, to: bind_end as Reg });
            }
            ends.push(self.emit(Op::Jmp { to: 0 }));
            for f in fails {
                self.land(f);
            }
            self.scope.truncate(scope);
            self.top = top0;
            total_high = total_high.max(self.high);
        }
        self.span = e.span;
        self.emit(Op::MatchFail);
        for at in ends {
            self.land(at);
        }
        self.high = total_high.max(outer_high).max(dirty);
        self.top = base;
    }

    /// Leave the function with the value in `src`.
    fn return_reg(&mut self, src: Reg) {
        match self.ret {
            Some(result) => {
                self.emit(Op::Take { dst: result, src });
                let at = self.emit(Op::Jmp { to: 0 });
                self.exits.push(at);
            }
            None => {
                self.emit(Op::Ret { src });
            }
        }
    }

    fn take_to(&mut self, inner: &'a Expr, dst: Reg) {
        match &inner.kind {
            ExprKind::Var(n) => match self.lookup(n) {
                Some(src) => {
                    if src != dst {
                        self.emit(Op::Take { dst, src });
                    }
                }
                None => self.expr_to(inner, dst),
            },
            ExprKind::Field(..) | ExprKind::Index(..) => match self.take_place(inner) {
                Some((root, steps)) => {
                    self.cx.code.takes.push(TakePlace { root, steps, at: inner.span.start });
                    let place = (self.cx.code.takes.len() - 1) as u32;
                    let done = self.emit(Op::TakePath { dst, place, to: 0 });
                    self.expr_to(inner, dst);
                    self.land(done);
                }
                None => self.expr_to(inner, dst),
            },
            _ => self.expr_to(inner, dst),
        }
    }

    fn take_place(&self, e: &'a Expr) -> Option<(Reg, Vec<Step<'a>>)> {
        match &e.kind {
            ExprKind::Var(n) => Some((self.lookup(n)?, Vec::new())),
            ExprKind::Field(b, name, _) => {
                let (root, mut steps) = self.take_place(b)?;
                steps.push(Step::Field(name));
                Some((root, steps))
            }
            ExprKind::Index(b, i) => {
                let idx = self.simple_index(i)?;
                let (root, mut steps) = self.take_place(b)?;
                steps.push(Step::Index(idx));
                Some((root, steps))
            }
            _ => None,
        }
    }

    fn simple_index(&self, e: &'a Expr) -> Option<Idx<'a>> {
        Some(match &e.kind {
            ExprKind::Int(n) => Idx::Int(*n),
            ExprKind::Str(segs) => Idx::Str(str_val(plain_str(segs)?)),
            ExprKind::Var(n) => Idx::Reg(self.lookup(n)?),
            ExprKind::Binary(op, a, b) => Idx::Bin(*op, Box::new(self.simple_index(a)?), Box::new(self.simple_index(b)?)),
            _ => return None,
        })
    }

    /// The place an assignment writes to; index expressions are evaluated
    /// here, from the variable outwards.
    fn place(&mut self, e: &'a Expr, steps: &mut Vec<PStep<'a>>) -> Reg {
        match &e.kind {
            ExprKind::Var(n) => match self.lookup(n) {
                Some(r) => r,
                None => {
                    self.cx.fail = true;
                    0
                }
            },
            ExprKind::Field(b, name, _) => {
                let r = self.place(b, steps);
                steps.push(PStep::Field(name));
                r
            }
            ExprKind::Index(b, i) => {
                let r = self.place(b, steps);
                let t = self.arg(i);
                steps.push(PStep::Index(t, i.span));
                r
            }
            _ => {
                self.cx.fail = true;
                0
            }
        }
    }

    fn add_place(&mut self, root: Reg, steps: Vec<PStep<'a>>, at: usize) -> u32 {
        self.cx.code.places.push(Place { root, steps, at });
        (self.cx.code.places.len() - 1) as u32
    }

    fn assert(&mut self, cond: &'a Expr) {
        match &cond.kind {
            ExprKind::Binary(BinOp::And, l, r) => {
                self.assert(l);
                self.assert(r);
            }
            ExprKind::Binary(op, l, r) if op.is_comparison() => {
                let mark = self.top;
                let a = self.arg(l);
                let b = self.arg(r);
                self.span = cond.span;
                self.emit(Op::AssertCmp { op: *op, a, b });
                self.emit(Op::Clear { from: a, to: b + 1 });
                self.top = mark;
            }
            _ => {
                let mark = self.top;
                let (src, _) = self.operand(cond, false);
                self.span = cond.span;
                self.emit(Op::Assert { src });
                self.top = mark;
            }
        }
    }

    fn stmt(&mut self, s: &'a Stmt) {
        match s {
            Stmt::Let { name, value, .. } => {
                let r = self.alloc();
                self.expr_to(value, r);
                if name == "_" {
                    self.emit(Op::Clear { from: r, to: r + 1 });
                    self.top = r as usize;
                } else {
                    self.scope.push((name.as_str(), r));
                }
            }
            Stmt::LetPat { pat, value, .. } => {
                let binds = self.alloc_binds(pat);
                let after = self.top;
                let outer_high = self.high;
                self.high = self.top;
                let t = self.arg(value);
                let mut fails = Vec::new();
                self.span = pat.span;
                self.pattern(pat, t, &binds, &mut fails);
                for f in fails {
                    self.land(f);
                }
                self.emit(Op::Clear { from: t, to: self.high as Reg });
                self.high = self.high.max(outer_high);
                self.top = after;
                self.scope.extend(binds);
            }
            Stmt::Assign { target, value, op: None } => {
                if let ExprKind::Var(n) = &target.kind {
                    match self.lookup(n) {
                        Some(r) => self.expr_to(value, r),
                        None => self.cx.fail = true,
                    }
                    return;
                }
                let mark = self.top;
                let v = self.arg(value);
                // One step from a variable has its own instruction.
                match &target.kind {
                    ExprKind::Index(b, i) => {
                        if let ExprKind::Var(n) = &b.kind {
                            if let Some(root) = self.lookup(n) {
                                let idx = self.arg(i);
                                let place = self.add_place(root, vec![PStep::Index(idx, i.span)], target.span.start);
                                self.span = i.span;
                                self.emit(Op::SetIndex { root, idx, src: v, place });
                                self.top = mark;
                                return;
                            }
                        }
                    }
                    ExprKind::Field(b, name, _) => {
                        if let ExprKind::Var(n) = &b.kind {
                            if let Some(root) = self.lookup(n) {
                                let name = self.cx.name(name);
                                self.span = target.span;
                                self.emit(Op::SetField { root, name, src: v });
                                self.top = mark;
                                return;
                            }
                        }
                    }
                    _ => {}
                }
                let mut steps = Vec::new();
                let root = self.place(target, &mut steps);
                let place = self.add_place(root, steps, target.span.start);
                self.span = target.span;
                self.emit(Op::SetPath { place, src: v });
                self.top = mark;
            }
            Stmt::Assign { target, value, op: Some(op) } => {
                let span = target.span.to(value.span);
                let mark = self.top;
                if let ExprKind::Var(n) = &target.kind {
                    let Some(x) = self.lookup(n) else {
                        self.cx.fail = true;
                        return;
                    };
                    // The old value is consumed: `s += part` appends in place.
                    if let Some(imm) = Self::small_int(value) {
                        self.span = span;
                        self.emit(Op::BinI { op: *op, dst: x, a: x, imm, ta: true });
                    } else {
                        let (b, tb) = self.operand(value, false);
                        self.span = span;
                        self.emit(Op::Bin { op: *op, dst: x, a: x, b, ta: true, tb });
                    }
                    self.top = mark;
                    return;
                }
                let mut steps = Vec::new();
                let root = self.place(target, &mut steps);
                let place = self.add_place(root, steps, target.span.start);
                let cur = self.alloc();
                self.span = target.span;
                self.emit(Op::GetPath { dst: cur, place });
                let rhs = self.arg(value);
                self.span = span;
                self.emit(Op::SetPathOp { place, op: *op, cur, rhs });
                self.top = mark;
            }
            Stmt::Expr(e) => self.expr_opt(e, None),
            Stmt::Return(v, sp) => {
                let mark = self.top;
                match (self.ret, v) {
                    (Some(result), Some(e)) => {
                        self.expr_to(e, result);
                        let at = self.emit(Op::Jmp { to: 0 });
                        self.exits.push(at);
                    }
                    (Some(result), None) => {
                        self.emit(Op::LoadUnit { dst: result });
                        let at = self.emit(Op::Jmp { to: 0 });
                        self.exits.push(at);
                    }
                    (None, Some(e)) => {
                        let (src, _) = self.operand(e, false);
                        self.span = *sp;
                        self.emit(Op::Ret { src });
                    }
                    (None, None) => {
                        let t = self.alloc();
                        self.emit(Op::LoadUnit { dst: t });
                        self.emit(Op::Ret { src: t });
                    }
                }
                self.top = mark;
            }
            Stmt::Break(_) | Stmt::Continue(_) => {
                let Some(l) = self.loops.last() else {
                    self.cx.fail = true;
                    return;
                };
                let (base, head) = (l.base, l.head);
                if self.top > base {
                    self.emit(Op::Clear { from: base as Reg, to: self.top as Reg });
                }
                if matches!(s, Stmt::Break(_)) {
                    let at = self.emit(Op::Jmp { to: 0 });
                    self.loops.last_mut().unwrap().breaks.push(at);
                } else {
                    self.emit(Op::Jmp { to: head });
                }
            }
            Stmt::While { cond, body } => {
                let head = self.here();
                self.span = cond.span;
                self.emit(Op::Tick);
                let exit = self.jump_unless(cond);
                self.loops.push(Loop { breaks: Vec::new(), head, base: self.top });
                self.block_to(body, None, true);
                // Back to the condition; the step it costs is counted here.
                self.span = cond.span;
                self.emit(Op::Loop { to: head + 1 });
                self.land(exit);
                for at in self.loops.pop().unwrap().breaks {
                    self.land(at);
                }
            }
            Stmt::For { pat, iter, body } => {
                let base = self.top;
                let scope = self.scope.len();
                let outer_high = self.high;
                self.high = self.top;
                let counted = match &iter.kind {
                    ExprKind::Call { name, args, .. }
                        if name == "range" && args.len() == 2 && !self.cx.code.fn_ids.contains_key("range") && self.lookup("range").is_none() =>
                    {
                        Some((&args[0].value, &args[1].value))
                    }
                    _ => None,
                };
                // Two hidden registers drive the loop.
                let (h1, h2) = match counted {
                    Some((from, to)) => {
                        let cur = self.arg(from);
                        let end = self.arg(to);
                        (cur, end)
                    }
                    None => {
                        let list = self.arg(iter);
                        let idx = self.alloc();
                        self.emit(Op::LoadInt { dst: idx, v: 0 });
                        (list, idx)
                    }
                };
                let simple = matches!(&pat.kind, PatKind::Bind(n) if n != "_");
                let binds = self.alloc_binds(pat);
                let item = if simple { binds[0].1 } else { self.alloc() };
                let head = self.here();
                self.span = iter.span;
                let exit = self.emit(match counted {
                    Some(_) => Op::ForRange { cur: h1, end: h2, dst: item, to: 0 },
                    None => Op::ForList { list: h1, idx: h2, dst: item, to: 0 },
                });
                if !simple {
                    let mark = self.top;
                    let mut fails = Vec::new();
                    self.pattern(pat, item, &binds, &mut fails);
                    for f in fails {
                        self.land(f);
                    }
                    if self.top > mark {
                        self.emit(Op::Clear { from: mark as Reg, to: self.high as Reg });
                    }
                    self.emit(Op::Clear { from: item, to: item + 1 });
                    self.top = mark;
                }
                self.scope.extend(binds);
                self.loops.push(Loop { breaks: Vec::new(), head, base: self.top });
                self.block_to(body, None, true);
                self.emit(Op::Jmp { to: head });
                self.land(exit);
                for at in self.loops.pop().unwrap().breaks {
                    self.land(at);
                }
                self.emit(Op::Clear { from: base as Reg, to: self.high as Reg });
                self.high = self.high.max(outer_high);
                self.scope.truncate(scope);
                self.top = base;
            }
            Stmt::Assert(cond, _) => self.assert(cond),
        }
    }

    fn call_to(&mut self, e: &'a Expr, dst: Reg) {
        let ExprKind::Call { name, args, method, .. } = &e.kind else { unreachable!() };
        let mark = self.top;
        let first = self.top as Reg;
        // `value.field(args)`: the function stored in a struct field.
        let by_field = *method
            && !crate::check::BUILTINS.contains(&name.as_str())
            && !self.cx.code.fn_ids.contains_key(name.as_str())
            && self.lookup(name).is_none();
        for (i, a) in args.iter().enumerate() {
            let r = self.arg(&a.value);
            if by_field && i == 0 {
                // Keep the function only: holding the whole value while
                // the arguments are computed would make its fields shared.
                let name = self.cx.name(name);
                self.span = e.span;
                self.emit(Op::Field { dst: r, src: r, name, take: true });
            }
        }
        let n = self.count(args.len());
        self.span = e.span;
        if by_field {
            self.emit(Op::CallValue { dst, f: first, first: first + 1, n: n - 1 });
            self.emit(Op::Clear { from: first, to: first + 1 });
            self.top = mark;
            return;
        }
        // A local variable that holds a function is called first.
        let local = self.lookup(name);
        let mut end = None;
        if let Some(f) = local {
            let other = self.emit(Op::JmpIfNotFn { src: f, to: 0 });
            self.emit(Op::CallValue { dst, f, first, n });
            end = Some(self.emit(Op::Jmp { to: 0 }));
            self.land(other);
        }
        if let Some(f) = self.cx.code.fn_ids.get(name.as_str()).copied() {
            self.emit(Op::Call { dst, f, first });
        } else if *method && !crate::check::BUILTINS.contains(&name.as_str()) {
            let name = self.cx.name(name);
            self.emit(Op::CallField { dst, name, first, n });
        } else if name == "len" && n == 1 {
            self.emit(Op::Len { dst, first });
        } else if name == "push" && n == 2 {
            self.emit(Op::Push { dst, first });
        } else {
            let name = self.cx.name(name);
            self.emit(Op::CallBuiltin { dst, name, first, n });
        }
        if let Some(end) = end {
            self.land(end);
        }
        self.top = mark;
    }

    fn function(mut self, f: &'a FnDecl) -> Func<'a> {
        for p in &f.params {
            let r = self.alloc();
            self.scope.push((p.name.as_str(), r));
        }
        for (i, r) in f.requires.iter().enumerate() {
            let mark = self.top;
            let (src, _) = self.operand(r, false);
            self.span = r.span;
            let i = self.count(i);
            self.emit(Op::Require { src, i });
            self.top = mark;
        }
        let returns_unit = f.ret.as_ref().map_or(true, |t| t.name == "Unit");
        let result = self.alloc();
        if returns_unit || !f.ensures.is_empty() {
            self.ret = Some(result);
            self.block_to(&f.body, if returns_unit { None } else { Some(result) }, false);
            for at in std::mem::take(&mut self.exits) {
                self.land(at);
            }
            if returns_unit {
                self.emit(Op::LoadUnit { dst: result });
            }
            self.scope.push(("result", result));
            for (i, r) in f.ensures.iter().enumerate() {
                let mark = self.top;
                let (src, _) = self.operand(r, false);
                self.span = r.span;
                let i = self.count(i);
                self.emit(Op::Ensure { src, i, result });
                self.top = mark;
            }
        } else {
            self.block_to(&f.body, Some(result), false);
        }
        self.emit(Op::Ret { src: result });
        Func { name: f.name.as_str(), name_span: f.name_span, traced: true, code: self.code, spans: self.spans, nregs: self.high, decl: Some(f) }
    }

    fn test(mut self, t: &'a TestDecl) -> Func<'a> {
        let result = self.alloc();
        self.ret = Some(result);
        self.block_to(&t.body, None, false);
        for at in std::mem::take(&mut self.exits) {
            self.land(at);
        }
        self.emit(Op::LoadUnit { dst: result });
        self.emit(Op::Ret { src: result });
        Func { name: t.name.as_str(), name_span: t.span, traced: false, code: self.code, spans: self.spans, nregs: self.high, decl: None }
    }
}

/// Compile a checked program. `None` when some function is too large for
/// the bytecode format; the caller then keeps the tree walker.
pub fn compile<'a>(prog: &'a Program) -> Option<Code<'a>> {
    let code = Code {
        funcs: Vec::new(),
        consts: Vec::new(),
        names: Vec::new(),
        lits: Vec::new(),
        updates: Vec::new(),
        tmpls: Vec::new(),
        takes: Vec::new(),
        places: Vec::new(),
        protos: Vec::new(),
        fn_ids: HashMap::default(),
        tests: HashMap::new(),
    };
    let mut cx = Cx { code, name_ids: HashMap::default(), consts: HashSet::new(), structs: HashMap::new(), payload: HashSet::new(), fail: false };
    let mut decls: Vec<&'a FnDecl> = Vec::new();
    for item in &prog.items {
        match item {
            Item::Fn(f) => {
                if f.broken || cx.code.fn_ids.contains_key(f.name.as_str()) {
                    return None; // not a checked program
                }
                if f.is_const {
                    cx.consts.insert(f.name.as_str());
                }
                cx.code.fn_ids.insert(f.name.as_str(), decls.len() as u32);
                decls.push(f);
            }
            Item::Struct(s) => {
                cx.structs.insert(s.name.as_str(), s);
            }
            Item::Enum(e) => {
                cx.payload.extend(e.variants.iter().filter(|v| !v.fields.is_empty()).map(|v| v.name.as_str()));
            }
            _ => {}
        }
    }
    // Named functions keep the first indexes; lambdas are added after them.
    for f in &decls {
        cx.code.funcs.push(Func { name: f.name.as_str(), name_span: f.name_span, traced: true, code: Vec::new(), spans: Vec::new(), nregs: 0, decl: Some(f) });
    }
    for (i, f) in decls.iter().enumerate() {
        let func = Fc::new(&mut cx).function(f);
        cx.code.funcs[i] = func;
    }
    for item in &prog.items {
        if let Item::Test(t) = item {
            let func = Fc::new(&mut cx).test(t);
            cx.code.funcs.push(func);
            cx.code.tests.insert(t as *const TestDecl as usize, (cx.code.funcs.len() - 1) as u32);
        }
    }
    if cx.fail {
        return None;
    }
    Some(cx.code)
}

// ----------------------------------------------------------------- machine

/// Store into a register. A number, truth value or `Unit` already there
/// needs no clean-up, and skipping it keeps the common path short.
#[inline(always)]
fn put<'a>(slot: &mut Value<'a>, v: Value<'a>) {
    if matches!(slot, Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::Unit) {
        std::mem::forget(std::mem::replace(slot, v));
    } else {
        *slot = v;
    }
}

/// Move or copy between registers. Numbers and truth values are written
/// field by field: the processor forwards such a small write to the next
/// read of it, but not when the value is then copied as one wide block.
#[inline(always)]
fn transfer<'a>(regs: &mut [Value<'a>], dst: Reg, src: Reg, consume: bool) {
    match &regs[src as usize] {
        Value::Int(n) => {
            let n = *n;
            put(&mut regs[dst as usize], Value::Int(n));
        }
        Value::Bool(b) => {
            let b = *b;
            put(&mut regs[dst as usize], Value::Bool(b));
        }
        Value::Float(x) => {
            let x = *x;
            put(&mut regs[dst as usize], Value::Float(x));
        }
        _ => {
            let v = if consume { take(&mut regs[src as usize]) } else { regs[src as usize].clone() };
            regs[dst as usize] = v;
        }
    }
}

/// `a op b` on two integers, written straight into `slot`. False when the
/// general path must handle it (overflow, division by zero).
#[inline(always)]
fn int_into<'a>(slot: &mut Value<'a>, op: BinOp, a: i64, b: i64) -> bool {
    let n = match op {
        BinOp::Add => a.checked_add(b),
        BinOp::Sub => a.checked_sub(b),
        BinOp::Mul => a.checked_mul(b),
        BinOp::Div if b != 0 => a.checked_div(b),
        BinOp::Rem if b != 0 => Some(a.checked_rem(b).unwrap_or(0)),
        BinOp::Div | BinOp::Rem | BinOp::And | BinOp::Or => None,
        _ => {
            put(slot, Value::Bool(int_cmp(op, a, b)));
            return true;
        }
    };
    match n {
        Some(n) => {
            put(slot, Value::Int(n));
            true
        }
        None => false,
    }
}

#[inline(always)]
fn take<'a>(slot: &mut Value<'a>) -> Value<'a> {
    std::mem::replace(slot, Value::Unit)
}

/// The same for two floats; these never fail.
#[inline(always)]
fn float_into<'a>(slot: &mut Value<'a>, op: BinOp, a: f64, b: f64) -> bool {
    let x = match op {
        BinOp::Add => a + b,
        BinOp::Sub => a - b,
        BinOp::Mul => a * b,
        BinOp::Div => a / b,
        BinOp::Rem => a % b,
        BinOp::Lt => return { put(slot, Value::Bool(a < b)); true },
        BinOp::Le => return { put(slot, Value::Bool(a <= b)); true },
        BinOp::Gt => return { put(slot, Value::Bool(a > b)); true },
        BinOp::Ge => return { put(slot, Value::Bool(a >= b)); true },
        BinOp::Eq => return { put(slot, Value::Bool(a == b)); true },
        BinOp::Ne => return { put(slot, Value::Bool(a != b)); true },
        BinOp::And | BinOp::Or => return false,
    };
    put(slot, Value::Float(x));
    true
}

/// The field called `name`. Names made by this backend share one
/// spelling, so the address is tried before the text.
#[inline(always)]
fn field_pos(fields: &[(&str, Value)], name: &str) -> usize {
    if let Some(i) = fields.iter().position(|(k, _)| std::ptr::eq(k.as_ptr(), name.as_ptr()) && k.len() == name.len()) {
        return i;
    }
    fields.iter().position(|(k, _)| *k == name).expect("checked field")
}

/// Are two variant names the same? Usually both are the one shared
/// spelling (same address); different names mostly differ at once.
#[inline(always)]
fn same_name(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    std::ptr::eq(a.as_ptr(), b.as_ptr()) || (a.as_bytes().last() == b.as_bytes().last() && a == b)
}

#[inline(always)]
fn int_cmp(op: BinOp, a: i64, b: i64) -> bool {
    match op {
        BinOp::Lt => a < b,
        BinOp::Le => a <= b,
        BinOp::Gt => a > b,
        BinOp::Ge => a >= b,
        BinOp::Eq => a == b,
        _ => a != b,
    }
}

fn idx_value<'a>(i: &Idx<'a>, regs: &[Value<'a>]) -> Option<Value<'a>> {
    Some(match i {
        Idx::Int(n) => Value::Int(*n),
        Idx::Str(s) => s.clone(),
        Idx::Reg(r) => regs[*r as usize].clone(),
        Idx::Bin(op, a, b) => match (idx_value(a, regs)?, idx_value(b, regs)?) {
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
    })
}

/// The slot a `TakePlace` names, if it exists (the twin of `place_mut`).
fn take_slot<'r, 'a>(p: &TakePlace<'a>, regs: &'r mut [Value<'a>]) -> Option<&'r mut Value<'a>> {
    let mut idx: Vec<Option<Value<'a>>> = Vec::new();
    for s in &p.steps {
        idx.push(match s {
            Step::Field(_) => None,
            Step::Index(i) => Some(idx_value(i, regs)?),
        });
    }
    let mut slot = &mut regs[p.root as usize];
    for (s, i) in p.steps.iter().zip(idx) {
        slot = match (s, slot) {
            (Step::Field(name), Value::Struct(sv)) => sv.fields_mut().iter_mut().find(|(k, _)| **k == **name).map(|(_, v)| v)?,
            (Step::Index(_), Value::List(items)) => match i {
                Some(Value::Int(n)) if n >= 0 && (n as usize) < items.len() => {
                    let len = items.len();
                    &mut cow(items, len)[n as usize]
                }
                _ => return None,
            },
            (Step::Index(_), Value::Map(m)) => {
                let len = m.len();
                cow(m, len).get_mut(&to_key(&i?))?
            }
            _ => return None,
        };
    }
    Some(slot)
}

impl<'a> Interp<'a> {
    /// Run compiled function `fi` in `frame`, whose first registers hold
    /// the arguments.
    pub(super) fn vm_call(&mut self, _code: &'a Code<'a>, fi: u32, mut stack: Vec<Value<'a>>, call_span: Span) -> R<'a, Value<'a>> {
        let r = self.vm_enter(fi, &mut stack, 0, call_span);
        stack.clear();
        self.frames.push(stack);
        r
    }

    /// Run function `fi` with its registers at `stack[base..]`; the
    /// arguments are already in the first of them. A call made by compiled
    /// code passes its own argument registers, so nothing is copied.
    fn vm_enter(&mut self, fi: u32, stack: &mut Vec<Value<'a>>, base: usize, call_span: Span) -> R<'a, Value<'a>> {
        let f = &self.code_ref().funcs[fi as usize];
        self.enter(f.name, call_span)?;
        let end = base + f.nregs;
        if stack.len() < end {
            stack.resize(end, Value::Unit);
        }
        let mut r = self.exec(f, stack, base);
        // The frame is given back empty.
        for v in &mut stack[base..end] {
            if !matches!(v, Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::Unit) {
                *v = Value::Unit;
            }
        }
        self.depth -= 1;
        if let Err(Ctrl::Err(d)) = &mut r {
            if d.span == NO_SPAN {
                d.span = call_span; // a broken `requires` is reported at the call
            }
            if f.traced && d.trace.len() < 8 && call_span != f.name_span {
                d.trace.push((f.name.to_string(), call_span));
            }
        }
        r
    }

    pub(super) fn vm_test(&mut self, code: &'a Code<'a>, t: &'a TestDecl) -> Result<(), Diag> {
        let fi = code.tests[&(t as *const TestDecl as usize)];
        let f = &code.funcs[fi as usize];
        let mut frame = self.frames.pop().unwrap_or_default();
        frame.resize(f.nregs, Value::Unit);
        let r = self.exec(f, &mut frame, 0);
        frame.clear();
        self.frames.push(frame);
        match r {
            Ok(_) => Ok(()),
            Err(Ctrl::Err(d)) => Err(*d),
            Err(_) => unreachable!("control flow escaped test"),
        }
    }

    pub(super) fn vm_fn(&mut self, code: &'a Code<'a>, name: &str, args: Vec<Value<'a>>, span: Span) -> R<'a, Value<'a>> {
        let fi = code.fn_ids[name];
        let mut frame = self.frames.pop().unwrap_or_default();
        frame.extend(args);
        self.vm_call(code, fi, frame, span)
    }

    pub(super) fn vm_closure(&mut self, code: &'a Code<'a>, c: &Closure<'a>, args: Vec<Value<'a>>, span: Span) -> R<'a, Value<'a>> {
        let mut frame = self.frames.pop().unwrap_or_default();
        frame.extend(args);
        self.vm_closure_frame(code, c, frame, span)
    }

    /// Call a compiled closure whose arguments are already in `frame`.
    pub(super) fn vm_closure_frame(&mut self, code: &'a Code<'a>, c: &Closure<'a>, mut frame: Vec<Value<'a>>, span: Span) -> R<'a, Value<'a>> {
        frame.extend(c.env.iter().map(|(_, v)| v.clone()));
        self.vm_call(code, c.proto, frame, span)
    }

    fn path_of(&mut self, p: &Place<'a>, regs: &[Value<'a>]) -> Vec<Acc<'a>> {
        let mut path = std::mem::take(&mut self.path_buf);
        path.clear();
        for s in &p.steps {
            path.push(match s {
                PStep::Field(n) => Acc::Field(n),
                PStep::Index(r, sp) => Acc::Index(regs[*r as usize].clone(), *sp),
            });
        }
        path
    }

    #[inline(never)]
    fn vm_bin(&mut self, op: BinOp, regs: &mut [Value<'a>], a: Reg, b: Reg, ta: bool, tb: bool, span: Span) -> R<'a, Value<'a>> {
        // The right side first: in `s += s` both are the same register.
        let r = if tb { take(&mut regs[b as usize]) } else { regs[b as usize].clone() };
        let l = if ta { take(&mut regs[a as usize]) } else { regs[a as usize].clone() };
        self.binop(op, l, r, span)
    }

    #[inline(never)]
    fn vm_text(&mut self, tmpl: &[Seg<'a>], regs: &mut [Value<'a>], first: Reg, span: Span) -> R<'a, Value<'a>> {
        let mut s = String::new();
        let mut next = first as usize;
        for seg in tmpl {
            match seg {
                Seg::Lit(t) => s.push_str(t),
                Seg::Expr => {
                    let v = take(&mut regs[next]);
                    next += 1;
                    match v {
                        // `s = "{s}more"`: a text nobody else holds is extended.
                        Value::Str(t) if s.is_empty() => s = Rc::try_unwrap(t).unwrap_or_else(|t| (*t).clone()),
                        v => s.push_str(&display(&v)),
                    }
                }
            }
            if s.len() > MAX_STR {
                return Err(rt("R0002", span, format!("this text would be longer than {MAX_STR} bytes")));
            }
        }
        Ok(Value::Str(Rc::new(s)))
    }

    #[inline(never)]
    fn vm_assert_cmp(&mut self, op: BinOp, lv: Value<'a>, rv: Value<'a>, span: Span) -> R<'a, ()> {
        let ok = self.binop(op, lv.clone(), rv.clone(), span)?;
        if ok == Value::Bool(true) {
            return Ok(());
        }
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
        Err(Ctrl::Err(Box::new(
            Diag::new("R0006", span, format!("assertion failed: `{}`", self.text(span))).label("this is false").help(text),
        )))
    }

    #[inline(never)]
    fn vm_contract(&mut self, f: &Func<'a>, regs: &[Value<'a>], requires: bool, i: usize, result: Reg, call_span: Span) -> Ctrl<'a> {
        let d = f.decl.expect("contracts belong to functions");
        if requires {
            let r = &d.requires[i];
            let shown: Vec<String> =
                d.params.iter().enumerate().filter(|(_, p)| p.name != "_").map(|(k, p)| format!("{} = {}", p.name, brief(&regs[k]))).collect();
            Ctrl::Err(Box::new(
                Diag::new("R0004", call_span, format!("precondition of `{}` violated: `{}`", d.name, self.text(r.span)))
                    .label("this call breaks the contract")
                    .help(format!("the caller must guarantee the condition; arguments were: {}", shown.join(", "))),
            ))
        } else {
            let r = &d.ensures[i];
            Ctrl::Err(Box::new(
                Diag::new("R0005", r.span, format!("postcondition of `{}` violated: `{}`", d.name, self.text(r.span)))
                    .label("this does not hold")
                    .help(format!("the bug is inside `{}`; it returned {}", d.name, brief(&regs[result as usize]))),
            ))
        }
    }

    #[inline(always)]
    fn code_ref(&self) -> &'a Code<'a> {
        self.code.expect("compiled program")
    }

    fn exec(&mut self, f: &'a Func<'a>, stack: &mut Vec<Value<'a>>, base: usize) -> R<'a, Value<'a>> {
        let ops = &f.code[..];
        let end = base + f.nregs;
        let mut regs = &mut stack[base..end];
        let mut pc = 0usize;
        loop {
            let at = pc;
            pc += 1;
            match ops[at] {
                Op::Move { dst, src } => transfer(regs, dst, src, false),
                Op::Take { dst, src } => transfer(regs, dst, src, true),
                Op::LoadK { dst, k } => regs[dst as usize] = self.code_ref().consts[k as usize].clone(),
                Op::LoadInt { dst, v } => put(&mut regs[dst as usize], Value::Int(v as i64)),
                Op::LoadBool { dst, v } => put(&mut regs[dst as usize], Value::Bool(v)),
                Op::LoadUnit { dst } => regs[dst as usize] = Value::Unit,
                Op::Clear { from, to } => {
                    for r in &mut regs[from as usize..to as usize] {
                        *r = Value::Unit;
                    }
                }
                Op::Bin { op, dst, a, b, ta, tb } => {
                    let done = match (&regs[a as usize], &regs[b as usize]) {
                        (Value::Int(x), Value::Int(y)) => {
                            let (x, y) = (*x, *y);
                            int_into(&mut regs[dst as usize], op, x, y)
                        }
                        (Value::Float(x), Value::Float(y)) => {
                            let (x, y) = (*x, *y);
                            float_into(&mut regs[dst as usize], op, x, y)
                        }
                        _ => false,
                    };
                    if !done {
                        let v = self.vm_bin(op, regs, a, b, ta, tb, f.spans[at])?;
                        regs[dst as usize] = v;
                    }
                }
                Op::AddI { dst, a, imm, ta } => {
                    let sum = match &regs[a as usize] {
                        Value::Int(x) => x.checked_add(imm as i64),
                        _ => None,
                    };
                    match sum {
                        Some(n) => put(&mut regs[dst as usize], Value::Int(n)),
                        None => self.vm_bin_imm(BinOp::Add, regs, dst, a, imm, ta, f.spans[at])?,
                    }
                }
                Op::SubI { dst, a, imm, ta } => {
                    let diff = match &regs[a as usize] {
                        Value::Int(x) => x.checked_sub(imm as i64),
                        _ => None,
                    };
                    match diff {
                        Some(n) => put(&mut regs[dst as usize], Value::Int(n)),
                        None => self.vm_bin_imm(BinOp::Sub, regs, dst, a, imm, ta, f.spans[at])?,
                    }
                }
                Op::RemI { dst, a, imm, ta } => {
                    // The divisor is a positive constant: nothing can fail.
                    let rem = match &regs[a as usize] {
                        Value::Int(x) => Some(*x % imm as i64),
                        _ => None,
                    };
                    match rem {
                        Some(n) => put(&mut regs[dst as usize], Value::Int(n)),
                        None => self.vm_bin_imm(BinOp::Rem, regs, dst, a, imm, ta, f.spans[at])?,
                    }
                }
                Op::Add { dst, a, b, ta, tb } => {
                    let sum = match (&regs[a as usize], &regs[b as usize]) {
                        (Value::Int(x), Value::Int(y)) => x.checked_add(*y),
                        _ => None,
                    };
                    match sum {
                        Some(n) => put(&mut regs[dst as usize], Value::Int(n)),
                        None => {
                            let done = match (&regs[a as usize], &regs[b as usize]) {
                                (Value::Float(x), Value::Float(y)) => {
                                    let (x, y) = (*x, *y);
                                    float_into(&mut regs[dst as usize], BinOp::Add, x, y)
                                }
                                _ => false,
                            };
                            if !done {
                                let v = self.vm_bin(BinOp::Add, regs, a, b, ta, tb, f.spans[at])?;
                                regs[dst as usize] = v;
                            }
                        }
                    }
                }
                Op::JmpLtINot { a, imm, ta, to } => {
                    let yes = match &regs[a as usize] {
                        Value::Int(x) => *x < imm as i64,
                        _ => {
                            let l = if ta { take(&mut regs[a as usize]) } else { regs[a as usize].clone() };
                            self.binop(BinOp::Lt, l, Value::Int(imm as i64), f.spans[at])? == Value::Bool(true)
                        }
                    };
                    if !yes {
                        pc = to as usize;
                    }
                }
                Op::Loop { to } => {
                    self.tick(f.spans[at])?;
                    pc = to as usize;
                }
                Op::BinI { op, dst, a, imm, ta } => {
                    let done = match &regs[a as usize] {
                        Value::Int(x) => {
                            let x = *x;
                            int_into(&mut regs[dst as usize], op, x, imm as i64)
                        }
                        _ => false,
                    };
                    if !done {
                        let l = if ta { take(&mut regs[a as usize]) } else { regs[a as usize].clone() };
                        let v = self.binop(op, l, Value::Int(imm as i64), f.spans[at])?;
                        regs[dst as usize] = v;
                    }
                }
                Op::Not { dst, src } => {
                    regs[dst as usize] = match &regs[src as usize] {
                        Value::Bool(b) => Value::Bool(!*b),
                        other => unreachable!("not {other:?}"),
                    }
                }
                Op::Jmp { to } => pc = to as usize,
                Op::JmpIfNot { cond, to } => {
                    if !matches!(regs[cond as usize], Value::Bool(true)) {
                        pc = to as usize;
                    }
                }
                Op::JmpCmpNot { op, a, b, ta, tb, to } => {
                    let yes = match (&regs[a as usize], &regs[b as usize]) {
                        (Value::Int(x), Value::Int(y)) => int_cmp(op, *x, *y),
                        (Value::Float(x), Value::Float(y)) => match op {
                            BinOp::Lt => x < y,
                            BinOp::Le => x <= y,
                            BinOp::Gt => x > y,
                            BinOp::Ge => x >= y,
                            BinOp::Eq => x == y,
                            _ => x != y,
                        },
                        _ => self.vm_bin(op, regs, a, b, ta, tb, f.spans[at])? == Value::Bool(true),
                    };
                    if !yes {
                        pc = to as usize;
                    }
                }
                Op::JmpCmpINot { op, a, imm, ta, to } => {
                    let yes = match &regs[a as usize] {
                        Value::Int(x) => int_cmp(op, *x, imm as i64),
                        _ => {
                            let l = if ta { take(&mut regs[a as usize]) } else { regs[a as usize].clone() };
                            self.binop(op, l, Value::Int(imm as i64), f.spans[at])? == Value::Bool(true)
                        }
                    };
                    if !yes {
                        pc = to as usize;
                    }
                }
                Op::Tick => self.tick(f.spans[at])?,
                Op::Call { dst, f: callee, first } => {
                    // The callee's frame starts at the argument registers.
                    let v = self.vm_enter(callee, stack, base + first as usize, f.spans[at])?;
                    regs = &mut stack[base..end];
                    match v {
                        Value::Int(n) => put(&mut regs[dst as usize], Value::Int(n)),
                        v => regs[dst as usize] = v,
                    }
                }
                Op::Field { dst, src, name, take: consume } => {
                    let name = self.code_ref().names[name as usize];
                    let v = match &regs[src as usize] {
                        Value::Struct(sv) => sv.fields()[field_pos(sv.fields(), name)].1.clone(),
                        other => unreachable!("field of {other:?}"),
                    };
                    if consume {
                        regs[src as usize] = Value::Unit;
                    }
                    regs[dst as usize] = v;
                }
                Op::SetIndex { root, idx, src, place } => {
                    let fast = match (&regs[root as usize], &regs[idx as usize]) {
                        (Value::List(items), Value::Int(n)) if *n >= 0 && (*n as usize) < items.len() && Rc::strong_count(items) == 1 => Some(*n as usize),
                        _ => None,
                    };
                    match fast {
                        Some(n) => {
                            let v = take(&mut regs[src as usize]);
                            if let Value::List(items) = &mut regs[root as usize] {
                                if let Some(list) = Rc::get_mut(items) {
                                    list[n] = v;
                                }
                            }
                        }
                        None => {
                            // Shared lists, maps and the errors: the general path.
                            let p = &self.code_ref().places[place as usize];
                            let path = self.path_of(p, regs);
                            let v = take(&mut regs[src as usize]);
                            COPY_AT.with(|c| c.set(p.at));
                            let r = set_path(&mut regs[p.root as usize], &path, v);
                            self.path_buf = path;
                            r?;
                        }
                    }
                }
                Op::SetField { root, name, src } => {
                    let v = take(&mut regs[src as usize]);
                    let name = self.code_ref().names[name as usize];
                    match &mut regs[root as usize] {
                        Value::Struct(sv) => {
                            let fs = sv.fields_mut();
                            let i = field_pos(fs, name);
                            fs[i].1 = v;
                        }
                        other => unreachable!("field of {other:?}"),
                    }
                }
                Op::Len { dst, first } => {
                    let n = match &regs[first as usize] {
                        Value::List(v) => v.len() as i64,
                        Value::Str(t) => t.chars().count() as i64,
                        Value::Map(m) => m.len() as i64,
                        other => unreachable!("len of {other:?}"),
                    };
                    regs[first as usize] = Value::Unit;
                    put(&mut regs[dst as usize], Value::Int(n));
                }
                Op::Push { dst, first } => {
                    let v = take(&mut regs[first as usize + 1]);
                    let mut l = take(&mut regs[first as usize]);
                    if let Value::List(items) = &mut l {
                        let n = items.len();
                        if Rc::strong_count(items) > 1 {
                            COPY_AT.with(|c| c.set(f.spans[at].start));
                            self.charge(n, f.spans[at])?;
                        }
                        cow(items, n).push(v);
                    }
                    regs[dst as usize] = l;
                }
                Op::Index { dst, a, b, ta, tb } => {
                    let v = match (&regs[a as usize], &regs[b as usize]) {
                        (Value::List(items), Value::Int(n)) => {
                            if *n < 0 || *n as usize >= items.len() {
                                return Err(index_err(*n, items.len(), f.spans[at]));
                            }
                            items[*n as usize].clone()
                        }
                        (Value::Map(m), k) => match m.get(&to_key(k)) {
                            Some(v) => v.clone(),
                            None => return Err(key_err(k, f.spans[at])),
                        },
                        other => unreachable!("index {other:?}"),
                    };
                    if ta {
                        regs[a as usize] = Value::Unit;
                    }
                    if tb {
                        regs[b as usize] = Value::Unit;
                    }
                    regs[dst as usize] = v;
                }
                Op::TestInt { src, k, to } => {
                    if regs[src as usize] != self.code_ref().consts[k as usize] {
                        pc = to as usize;
                    }
                }
                Op::TestVariant { src, name, n, to } => {
                    let same = match &regs[src as usize] {
                        Value::Variant(v) => v.fields().len() == n as usize && same_name(v.name(), self.code_ref().names[name as usize]),
                        _ => false,
                    };
                    if !same {
                        pc = to as usize;
                    }
                }
                Op::Item { dst, src, i } => {
                    let v = match &regs[src as usize] {
                        Value::Variant(v) => v.fields()[i as usize].clone(),
                        Value::Tuple(fields) => fields[i as usize].clone(),
                        other => unreachable!("item of {other:?}"),
                    };
                    regs[dst as usize] = v;
                }
                Op::Ret { src } => {
                    return Ok(match &regs[src as usize] {
                        Value::Int(n) => Value::Int(*n),
                        _ => take(&mut regs[src as usize]),
                    })
                }
                Op::ForList { list, idx, dst, to } => {
                    let Value::Int(i) = regs[idx as usize] else { unreachable!("loop counter") };
                    let item = match &regs[list as usize] {
                        Value::List(items) => items.get(i as usize).cloned(),
                        other => unreachable!("for over {other:?}"),
                    };
                    match item {
                        Some(v) => {
                            put(&mut regs[idx as usize], Value::Int(i + 1));
                            put(&mut regs[dst as usize], v);
                            self.tick(f.spans[at])?;
                        }
                        None => pc = to as usize,
                    }
                }
                Op::ForRange { cur, end, dst, to } => {
                    let (Value::Int(i), Value::Int(e)) = (&regs[cur as usize], &regs[end as usize]) else { unreachable!("checked range") };
                    let (i, e) = (*i, *e);
                    if i < e {
                        put(&mut regs[cur as usize], Value::Int(i + 1));
                        put(&mut regs[dst as usize], Value::Int(i));
                        self.tick(f.spans[at])?;
                    } else {
                        pc = to as usize;
                    }
                }
                Op::Require { src, i } => {
                    if regs[src as usize] != Value::Bool(true) {
                        return Err(self.vm_contract(f, regs, true, i as usize, 0, NO_SPAN));
                    }
                }
                Op::Try { dst, src, to } => {
                    let ok = match &regs[src as usize] {
                        Value::Variant(v) if v.name() == "Ok" || v.name() == "Some" => Some(v.fields()[0].clone()),
                        _ => None,
                    };
                    if let Some(v) = ok {
                        regs[src as usize] = Value::Unit;
                        regs[dst as usize] = v;
                        pc = to as usize;
                    }
                }
                op => pc = self.exec_rare(f, regs, op, at, pc)?,
            }
        }
    }

    /// An operation with a constant on the right, the general way: the
    /// operand is not a small integer, or the result does not fit.
    #[cold]
    #[inline(never)]
    fn vm_bin_imm(&mut self, op: BinOp, regs: &mut [Value<'a>], dst: Reg, a: Reg, imm: i16, ta: bool, span: Span) -> R<'a, ()> {
        let l = if ta { take(&mut regs[a as usize]) } else { regs[a as usize].clone() };
        regs[dst as usize] = self.binop(op, l, Value::Int(imm as i64), span)?;
        Ok(())
    }

    /// The instructions that are not worth keeping in the main loop: it
    /// stays small, and its variables stay in machine registers.
    #[inline(never)]
    fn exec_rare(&mut self, f: &'a Func<'a>, regs: &mut [Value<'a>], op: Op, at: usize, mut pc: usize) -> R<'a, usize> {
        let code = self.code.expect("compiled program");
        // The caller fills in where the call was (see `vm_call`).
        let call_span = NO_SPAN;
        match op {
            Op::Global { dst, name } => regs[dst as usize] = self.constant(code.names[name as usize], f.spans[at])?.expect("a constant"),
            Op::Neg { dst, src } => {
                regs[dst as usize] = match &regs[src as usize] {
                    Value::Int(n) => Value::Int(n.checked_neg().ok_or_else(|| rt("R0002", f.spans[at], "integer overflow in negation"))?),
                    Value::Float(x) => Value::Float(-*x),
                    other => unreachable!("neg {other:?}"),
                }
            }
            Op::JmpIfNotFn { src, to } => {
                if !matches!(regs[src as usize], Value::Closure(_) | Value::FnRef(_)) {
                    pc = to as usize;
                }
            }
            Op::CallValue { dst, f: fr, first, n } => {
                let fv = regs[fr as usize].clone();
                let args: Vec<Value<'a>> = regs[first as usize..first as usize + n as usize].iter_mut().map(take).collect();
                let v = self.call_value(&fv, args, f.spans[at])?;
                regs[dst as usize] = v;
            }
            Op::CallBuiltin { dst, name, first, n } => {
                let args: Vec<Value<'a>> = regs[first as usize..first as usize + n as usize].iter_mut().map(take).collect();
                let v = self.call_builtin(code.names[name as usize], args, f.spans[at])?;
                regs[dst as usize] = v;
            }
            Op::CallField { dst, name, first, n } => {
                let name = code.names[name as usize];
                let fv = match &regs[first as usize] {
                    Value::Struct(sv) => sv.fields().iter().find(|(k, _)| **k == *name).expect("checked field").1.clone(),
                    other => unreachable!("field call on {other:?}"),
                };
                regs[first as usize] = Value::Unit;
                let args: Vec<Value<'a>> = regs[first as usize + 1..first as usize + n as usize].iter_mut().map(take).collect();
                let v = self.call_value(&fv, args, f.spans[at])?;
                regs[dst as usize] = v;
            }
            Op::MakeList { dst, first, n } => {
                let items: Vec<Value<'a>> = regs[first as usize..first as usize + n as usize].iter_mut().map(take).collect();
                regs[dst as usize] = list_val(items);
            }
            Op::MakeTuple { dst, first, n } => {
                let items: Vec<Value<'a>> = regs[first as usize..first as usize + n as usize].iter_mut().map(take).collect();
                regs[dst as usize] = Value::Tuple(Rc::new(items));
            }
            Op::MakeVariant { dst, name, first, n } => {
                // The fields go from the registers straight into the value.
                let v = Obj::new(code.names[name as usize], regs[first as usize..first as usize + n as usize].iter_mut().map(take));
                regs[dst as usize] = Value::Variant(v);
            }
            Op::MakeStruct { dst, lit, first } => {
                let lit = &code.lits[lit as usize];
                let fields = lit.fields.iter().zip(&lit.order).map(|(name, ai)| (*name, take(&mut regs[first as usize + *ai as usize])));
                let v = Obj::new(lit.name, fields);
                regs[dst as usize] = Value::Struct(v);
            }
            Op::Update { dst, names, first, base } => {
                let mut v = take(&mut regs[base as usize]);
                if let Value::Struct(sv) = &mut v {
                    let fs = sv.fields_mut();
                    for (i, name) in code.updates[names as usize].iter().enumerate() {
                        fs.iter_mut().find(|(k, _)| **k == **name).expect("checked field").1 = take(&mut regs[first as usize + i]);
                    }
                }
                regs[dst as usize] = v;
            }
            Op::NewMap { dst } => regs[dst as usize] = Value::Map(Rc::new(BTreeMap::new())),
            Op::Text { dst, tmpl, first } => {
                let v = self.vm_text(&code.tmpls[tmpl as usize], regs, first, f.spans[at])?;
                regs[dst as usize] = v;
            }
            Op::Closure { dst, proto } => {
                let p = &code.protos[proto as usize];
                let env = p.caps.iter().map(|(n, r)| (*n, regs[*r as usize].clone())).collect();
                regs[dst as usize] = Value::Closure(Rc::new(Closure { params: p.params, body: p.body, env, proto: p.func }));
            }
            Op::TestStr { src, k, to } => {
                let same = match (&regs[src as usize], &code.consts[k as usize]) {
                    (Value::Str(a), Value::Str(b)) => **a == **b,
                    _ => false,
                };
                if !same {
                    pc = to as usize;
                }
            }
            Op::TestBool { src, v, to } => {
                if regs[src as usize] != Value::Bool(v) {
                    pc = to as usize;
                }
            }
            Op::MatchFail => return Err(rt("R0010", f.spans[at], "no arm of this `match` matched the value".to_string())),
            Op::TakePath { dst, place, to } => {
                let p = &code.takes[place as usize];
                COPY_AT.with(|c| c.set(p.at));
                if let Some(slot) = take_slot(p, regs) {
                    let v = take(slot);
                    regs[dst as usize] = v;
                    pc = to as usize;
                }
            }
            Op::GetPath { dst, place } => {
                let p = &code.places[place as usize];
                let path = self.path_of(p, regs);
                let v = get_path(&regs[p.root as usize], &path);
                self.path_buf = path;
                regs[dst as usize] = v?;
            }
            Op::SetPath { place, src } => {
                let p = &code.places[place as usize];
                let path = self.path_of(p, regs);
                let v = take(&mut regs[src as usize]);
                COPY_AT.with(|c| c.set(p.at));
                let r = set_path(&mut regs[p.root as usize], &path, v);
                self.path_buf = path;
                r?;
            }
            Op::SetPathOp { place, op, cur, rhs } => {
                let p = &code.places[place as usize];
                let path = self.path_of(p, regs);
                let curv = take(&mut regs[cur as usize]);
                let rhsv = take(&mut regs[rhs as usize]);
                // A text leaves its place while it grows, so that it can
                // be appended to in place (unless the right side replaced it).
                let mut r = Ok(());
                if let Value::Str(t) = &curv {
                    if matches!(get_path(&regs[p.root as usize], &path), Ok(Value::Str(now)) if Rc::ptr_eq(&now, t)) {
                        r = set_path(&mut regs[p.root as usize], &path, Value::Unit);
                    }
                }
                let r = match r {
                    Ok(()) => match self.binop(op, curv, rhsv, f.spans[at]) {
                        Ok(new) => {
                            COPY_AT.with(|c| c.set(p.at));
                            set_path(&mut regs[p.root as usize], &path, new)
                        }
                        Err(e) => Err(e),
                    },
                    Err(e) => Err(e),
                };
                self.path_buf = path;
                r?;
            }
            Op::Ensure { src, i, result } => {
                if regs[src as usize] != Value::Bool(true) {
                    return Err(self.vm_contract(f, regs, false, i as usize, result, call_span));
                }
            }
            Op::Assert { src } => {
                if regs[src as usize] != Value::Bool(true) {
                    let span = f.spans[at];
                    return Err(Ctrl::Err(Box::new(
                        Diag::new("R0006", span, format!("assertion failed: `{}`", self.text(span))).label("this is false"),
                    )));
                }
            }
            Op::AssertCmp { op, a, b } => {
                let (lv, rv) = (regs[a as usize].clone(), regs[b as usize].clone());
                self.vm_assert_cmp(op, lv, rv, f.spans[at])?;
            }
            other => unreachable!("handled in the main loop: {other:?}"),
        }
        Ok(pc)
    }
}
