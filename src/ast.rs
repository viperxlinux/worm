#![allow(dead_code)]
use crate::diag::Span;

#[derive(Debug, Clone)]
pub struct Program {
    pub items: Vec<Item>,
}

#[derive(Debug, Clone)]
pub enum Item {
    Fn(FnDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Test(TestDecl),
    /// `import "other.worm"`: path relative to the importing file.
    Import(String, Span),
}

#[derive(Debug, Clone)]
pub struct TypeExpr {
    pub name: String,
    /// Type arguments. For `Fn(A, B) -> R` these are `[A, B, R]`.
    pub args: Vec<TypeExpr>,
    /// Effects of a function type: `Fn(Str) -> Unit ! io`.
    pub effects: Vec<(String, Span)>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct FnDecl {
    pub name: String,
    pub name_span: Span,
    pub tparams: Vec<(String, Span)>,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    pub effects: Vec<(String, Span)>,
    /// Offset right after the signature, where an effect can be inserted.
    pub sig_end: usize,
    /// The return type when it is a function type written without
    /// parentheses: an effect added after it would bind to that type.
    pub ret_fn: Option<Span>,
    pub requires: Vec<Expr>,
    pub ensures: Vec<Expr>,
    pub body: Block,
    /// The signature parsed but the rest did not: the body is a placeholder,
    /// kept so that calls to this function can still be type-checked.
    pub broken: bool,
    /// `const name: T = value`: a function without parameters whose name
    /// alone stands for its value.
    pub is_const: bool,
}

#[derive(Debug, Clone)]
pub struct StructDecl {
    pub name: String,
    pub span: Span,
    pub tparams: Vec<(String, Span)>,
    pub fields: Vec<(String, Span, TypeExpr)>,
}

#[derive(Debug, Clone)]
pub struct VariantDecl {
    pub name: String,
    pub span: Span,
    pub fields: Vec<TypeExpr>,
}

#[derive(Debug, Clone)]
pub struct EnumDecl {
    pub name: String,
    pub span: Span,
    pub tparams: Vec<(String, Span)>,
    pub variants: Vec<VariantDecl>,
}

#[derive(Debug, Clone)]
pub struct TestDecl {
    pub name: String,
    /// `test "..." fails R0004 { ... }`: the runtime error this test must end with.
    pub fails: Option<(String, Span)>,
    pub span: Span,
    pub effects: Vec<(String, Span)>,
    pub sig_end: usize,
    pub body: Block,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Let { name: String, name_span: Span, kw_span: Span, mutable: bool, ty: Option<TypeExpr>, value: Expr },
    /// `let (a, b) = pair`
    LetPat { pat: Pattern, mutable: bool, value: Expr },
    /// `op` is set for `+=`, `-=`, `*=`, `/=`; then `value` is the right-hand side only.
    Assign { target: Expr, value: Expr, op: Option<BinOp> },
    Expr(Expr),
    Return(Option<Expr>, Span),
    Break(Span),
    Continue(Span),
    While { cond: Expr, body: Block },
    For { pat: Pattern, iter: Expr, body: Block },
    Assert(Expr, Span),
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum StrSeg {
    Lit(String),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Arg {
    pub name: Option<(String, Span)>,
    pub value: Expr,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(Vec<StrSeg>),
    Var(String),
    /// Bare capitalised name: `None`, `Red`.
    Ctor(String),
    /// `f(a, b)`; also the desugaring of `a.f(b)` (then `method` is true).
    Call { name: String, name_span: Span, args: Vec<Arg>, method: bool },
    /// Calling the result of an expression: `make()(3)`, `handlers[0](x)`.
    CallValue(Box<Expr>, Vec<Arg>),
    /// `Some(1)`, `Circle(2.0)`, `Point(x: 1, y: 2)`, and the struct update
    /// `Point(..p, x: 5)` where `base` is `p`.
    CtorCall { name: String, name_span: Span, args: Vec<Arg>, base: Option<Box<Expr>> },
    /// A read of a variable or field that is its last use, so the value is
    /// moved out instead of copied. Inserted by the parser (see `mark_moves`),
    /// never written by the user.
    Take(Box<Expr>),
    Field(Box<Expr>, String, Span),
    Index(Box<Expr>, Box<Expr>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    If(Box<Expr>, Block, Option<Box<Expr>>),
    Match(Box<Expr>, Vec<Arm>),
    Try(Box<Expr>),
    List(Vec<Expr>),
    /// `(a, b)`; the empty tuple `()` is the Unit value.
    Tuple(Vec<Expr>),
    Block(Block),
    /// `fn(x, y: Int) => body`. `names` lists every identifier used in the
    /// body, so the interpreter captures only what the closure can touch.
    Lambda { params: Vec<LambdaParam>, body: Box<Expr>, names: Vec<String> },
}

#[derive(Debug, Clone)]
pub struct LambdaParam {
    pub name: String,
    pub span: Span,
    pub ty: Option<TypeExpr>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinOp {
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "&&",
            BinOp::Or => "||",
        }
    }
    pub fn is_comparison(self) -> bool {
        matches!(self, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge)
    }
}

#[derive(Debug, Clone)]
pub struct Arm {
    pub pat: Pattern,
    /// `pattern if condition => ...`
    pub guard: Option<Expr>,
    pub body: Expr,
}

#[derive(Debug, Clone)]
pub struct Pattern {
    pub kind: PatKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum PatKind {
    Wild,
    Bind(String),
    Int(i64),
    Str(String),
    Bool(bool),
    Variant(String, Vec<Pattern>),
    Tuple(Vec<Pattern>),
}

/// How many times variable `x` is read anywhere inside `e`.
pub fn count_var(e: &Expr, x: &str) -> usize {
    let block = |b: &Block| b.stmts.iter().map(|s| count_stmt(s, x)).sum::<usize>();
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Ctor(_) => 0,
        ExprKind::Str(segs) => segs
            .iter()
            .map(|s| match s {
                StrSeg::Expr(e) => count_var(e, x),
                StrSeg::Lit(_) => 0,
            })
            .sum(),
        ExprKind::Var(n) => (n == x) as usize,
        ExprKind::Call { name, args, .. } => {
            (name == x) as usize + args.iter().map(|a| count_var(&a.value, x)).sum::<usize>()
        }
        ExprKind::CtorCall { args, base, .. } => {
            args.iter().map(|a| count_var(&a.value, x)).sum::<usize>() + base.as_ref().map_or(0, |b| count_var(b, x))
        }
        ExprKind::CallValue(f, args) => count_var(f, x) + args.iter().map(|a| count_var(&a.value, x)).sum::<usize>(),
        ExprKind::Take(inner) => count_var(inner, x),
        ExprKind::Field(b, _, _) | ExprKind::Unary(_, b) | ExprKind::Try(b) => count_var(b, x),
        ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => count_var(a, x) + count_var(b, x),
        ExprKind::If(c, t, e) => count_var(c, x) + block(t) + e.as_ref().map_or(0, |e| count_var(e, x)),
        ExprKind::Match(s, arms) => {
            count_var(s, x)
                + arms.iter().map(|a| count_var(&a.body, x) + a.guard.as_ref().map_or(0, |g| count_var(g, x))).sum::<usize>()
        }
        ExprKind::List(items) | ExprKind::Tuple(items) => items.iter().map(|i| count_var(i, x)).sum(),
        ExprKind::Block(b) => block(b),
        // A lambda may run many times: treat any mention as "many".
        ExprKind::Lambda { names, .. } => 2 * names.iter().filter(|n| *n == x).count(),
    }
}

fn count_stmt(s: &Stmt, x: &str) -> usize {
    let block = |b: &Block| b.stmts.iter().map(|s| count_stmt(s, x)).sum::<usize>();
    match s {
        Stmt::Let { value, .. } | Stmt::LetPat { value, .. } => count_var(value, x),
        Stmt::Assign { target, value, .. } => count_var(target, x) + count_var(value, x),
        Stmt::Expr(e) | Stmt::Assert(e, _) => count_var(e, x),
        Stmt::Return(e, _) => e.as_ref().map_or(0, |e| count_var(e, x)),
        Stmt::Break(_) | Stmt::Continue(_) => 0,
        // Loop bodies run many times.
        Stmt::While { cond, body } => 2 * (count_var(cond, x) + block(body)),
        Stmt::For { iter, body, .. } => count_var(iter, x) + 2 * block(body),
    }
}

fn same_place(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Var(x), ExprKind::Var(y)) => x == y,
        (ExprKind::Field(ba, na, _), ExprKind::Field(bb, nb, _)) => na == nb && same_place(ba, bb),
        // Only indexes that cannot have side effects: a variable or a literal.
        (ExprKind::Index(ba, ia), ExprKind::Index(bb, ib)) => {
            same_place(ba, bb) && same_index(ia, ib)
        }
        _ => false,
    }
}

/// The same side-effect-free index: a variable, a literal, or integer
/// arithmetic over those (`i % 2`, `n - 1`).
fn same_index(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Var(x), ExprKind::Var(y)) => x == y,
        (ExprKind::Int(x), ExprKind::Int(y)) => x == y,
        (ExprKind::Str(x), ExprKind::Str(y)) => match (plain_str(x), plain_str(y)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        },
        (ExprKind::Binary(o1, a1, b1), ExprKind::Binary(o2, a2, b2)) => {
            o1 == o2
                && matches!(o1, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem)
                && same_index(a1, a2)
                && same_index(b1, b2)
        }
        _ => false,
    }
}

/// The text of a string literal without interpolation.
pub fn plain_str(segs: &[StrSeg]) -> Option<&str> {
    match segs {
        [] => Some(""),
        [StrSeg::Lit(t)] => Some(t),
        _ => None,
    }
}

fn root_name(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Var(x) => Some(x),
        ExprKind::Field(b, _, _) | ExprKind::Index(b, _) => root_name(b),
        _ => None,
    }
}

/// Variables used as an index anywhere in the place `e`.
fn index_vars<'e>(e: &'e Expr, out: &mut Vec<&'e str>) {
    match &e.kind {
        ExprKind::Field(b, _, _) => index_vars(b, out),
        ExprKind::Index(b, i) => {
            index_vars(b, out);
            fn vars<'e>(e: &'e Expr, out: &mut Vec<&'e str>) {
                match &e.kind {
                    ExprKind::Var(x) => out.push(x),
                    ExprKind::Binary(_, a, b) => {
                        vars(a, out);
                        vars(b, out);
                    }
                    _ => {}
                }
            }
            vars(i, out);
        }
        _ => {}
    }
}

/// Can evaluating `e` leave through `break` or `continue`? (Then a value
/// moved out earlier in the same expression would never be put back.)
fn has_jump(e: &Expr) -> bool {
    let block = |b: &Block| b.stmts.iter().any(stmt_has_jump);
    let args = |a: &[Arg]| a.iter().any(|a| has_jump(&a.value));
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Ctor(_) | ExprKind::Var(_) => false,
        ExprKind::Str(segs) => segs.iter().any(|s| matches!(s, StrSeg::Expr(e) if has_jump(e))),
        ExprKind::Call { args: a, .. } => args(a),
        ExprKind::CtorCall { args: a, base, .. } => args(a) || base.as_ref().is_some_and(|b| has_jump(b)),
        ExprKind::CallValue(f, a) => has_jump(f) || args(a),
        ExprKind::Take(b) | ExprKind::Field(b, _, _) | ExprKind::Unary(_, b) | ExprKind::Try(b) => has_jump(b),
        ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => has_jump(a) || has_jump(b),
        ExprKind::If(c, t, e) => has_jump(c) || block(t) || e.as_ref().is_some_and(|e| has_jump(e)),
        ExprKind::Match(s, arms) => {
            has_jump(s) || arms.iter().any(|a| has_jump(&a.body) || a.guard.as_ref().is_some_and(has_jump))
        }
        ExprKind::List(items) | ExprKind::Tuple(items) => items.iter().any(has_jump),
        ExprKind::Block(b) => block(b),
        ExprKind::Lambda { .. } => false,
    }
}

fn stmt_has_jump(s: &Stmt) -> bool {
    match s {
        Stmt::Break(_) | Stmt::Continue(_) => true,
        Stmt::Let { value, .. } | Stmt::LetPat { value, .. } => has_jump(value),
        Stmt::Assign { target, value, .. } => has_jump(target) || has_jump(value),
        Stmt::Expr(e) | Stmt::Assert(e, _) => has_jump(e),
        Stmt::Return(e, _) => e.as_ref().is_some_and(has_jump),
        // Conservative: a jump inside a nested loop stays inside it, but
        // telling the two apart is not worth the code.
        Stmt::While { cond, body } => has_jump(cond) || body.stmts.iter().any(stmt_has_jump),
        Stmt::For { iter, body, .. } => has_jump(iter) || body.stmts.iter().any(stmt_has_jump),
    }
}

fn spine_args(e: &mut Expr) -> Option<&mut Vec<Arg>> {
    match &mut e.kind {
        ExprKind::Call { args, .. } | ExprKind::CtorCall { args, .. } => Some(args),
        _ => None,
    }
}

/// In `call`, turn every direct argument (also of directly nested calls)
/// accepted by `movable` into a `Take`.
fn take_args(call: &mut Expr, movable: &dyn Fn(&Expr) -> bool) {
    let Some(args) = spine_args(call) else { return };
    for a in args {
        if movable(&a.value) {
            let span = a.value.span;
            let inner = std::mem::replace(&mut a.value, Expr { kind: ExprKind::Bool(false), span });
            a.value = Expr { kind: ExprKind::Take(Box::new(inner)), span };
        } else {
            take_args(&mut a.value, movable);
        }
    }
}

/// `x = f(x, ...)` and `s.items = push(s.items, v)`: the old value of the
/// target is dead once the call starts, so move it into the call. Without
/// this every such update would copy the whole list.
pub fn mark_assign_move(target: &Expr, value: &mut Expr) {
    let Some(root) = root_name(target) else { return };
    let mut idx = Vec::new();
    index_vars(target, &mut idx);
    // The index variables may be read by the moved argument only, so
    // nothing in `value` can change which element is meant.
    // Every mention in `value` belongs to the one copy of the target in it.
    // Reading an index variable elsewhere is harmless; only a statement
    // inside `value` could change it.
    let mut may_assign = false;
    visit(value, &mut |e| may_assign |= matches!(e.kind, ExprKind::Block(_) | ExprKind::If(..) | ExprKind::Match(..)));
    if count_var(value, root) == count_var(target, root)
        && idx.iter().all(|i| *i != root && (!may_assign || count_var(value, i) == count_var(target, i)))
        && !has_jump(value)
    {
        // `place = place + part` and `place = "{place}..."`: the old text is
        // the first thing evaluated and is dead from then on.
        fn wrap(e: &mut Expr) {
            let span = e.span;
            let inner = std::mem::replace(e, Expr { kind: ExprKind::Bool(false), span });
            *e = Expr { kind: ExprKind::Take(Box::new(inner)), span };
        }
        match &mut value.kind {
            ExprKind::Binary(BinOp::Add, left, _) if same_place(left, target) => wrap(left),
            ExprKind::Str(segs) => {
                if let Some(StrSeg::Expr(first)) = segs.iter_mut().find(|s| !matches!(s, StrSeg::Lit(t) if t.is_empty())) {
                    if same_place(first, target) {
                        wrap(first);
                    }
                }
            }
            _ => take_args(value, &|arg| same_place(arg, target)),
        }
    }
}

/// In tail position (the final expression of a function body, or a
/// `return`), a variable passed straight to a call is never read again.
fn mark_tail(e: &mut Expr) {
    match &mut e.kind {
        ExprKind::Call { .. } | ExprKind::CtorCall { .. } => {
            if has_jump(e) {
                return;
            }
            let snapshot = e.clone();
            take_args(e, &|arg| matches!(&arg.kind, ExprKind::Var(x) if count_var(&snapshot, x) == 1));
        }
        ExprKind::If(_, then, els) => {
            mark_tail_block(then, true);
            if let Some(el) = els {
                mark_tail(el);
            }
        }
        ExprKind::Match(_, arms) => arms.iter_mut().for_each(|a| mark_tail(&mut a.body)),
        ExprKind::Block(b) => mark_tail_block(b, true),
        _ => {}
    }
}

fn mark_returns(e: &mut Expr) {
    match &mut e.kind {
        ExprKind::If(_, then, els) => {
            mark_tail_block(then, false);
            if let Some(el) = els {
                mark_returns(el);
            }
        }
        ExprKind::Match(_, arms) => arms.iter_mut().for_each(|a| mark_returns(&mut a.body)),
        ExprKind::Block(b) => mark_tail_block(b, false),
        _ => {}
    }
}

/// Mark moves in every `return` of `b`, and in its final expression when the
/// block itself is in tail position.
pub fn mark_tail_block(b: &mut Block, tail: bool) {
    let n = b.stmts.len();
    for (i, s) in b.stmts.iter_mut().enumerate() {
        match s {
            Stmt::Return(Some(e), _) => mark_tail(e),
            Stmt::Expr(e) if tail && i + 1 == n => mark_tail(e),
            Stmt::Expr(e) => mark_returns(e),
            Stmt::While { body, .. } | Stmt::For { body, .. } => mark_tail_block(body, false),
            _ => {}
        }
    }
}

/// Does this loop body contain a `break` that exits *this* loop?
pub fn has_break(b: &Block) -> bool {
    fn in_expr(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::If(_, t, el) => has_break(t) || el.as_ref().map_or(false, |e| in_expr(e)),
            ExprKind::Match(_, arms) => arms.iter().any(|a| in_expr(&a.body)),
            ExprKind::Block(b) => has_break(b),
            _ => false,
        }
    }
    b.stmts.iter().any(|s| match s {
        Stmt::Break(_) => true,
        Stmt::Expr(e) | Stmt::Let { value: e, .. } | Stmt::LetPat { value: e, .. } | Stmt::Assign { value: e, .. } => {
            in_expr(e)
        }
        _ => false,
    })
}

pub const WILD: Pattern = Pattern { kind: PatKind::Wild, span: Span { start: 0, end: 0 } };

// ---------------------------------------------------------------------------
// Last-use moves.
//
// A read of a local variable that nothing can read again hands the value
// over instead of sharing it, so `fn add(xs: List[Int], x: Int) -> List[Int]
// { push(xs, x) }` called as `ys = add(ys, 1)` never copies the list.
//
// This is a classic backward liveness analysis, run per function (and per
// lambda body) over the tree in reverse evaluation order: a variable read
// while it is not live afterwards is its last use. It works on names, which
// is exact as long as a name means one variable at a time, so two kinds of
// names are never moved ("blocked"):
//   * a name declared while already in scope (shadowing);
//   * a name read while not in scope: a global, or in a lambda body a
//     captured variable, which must survive for the next call.

type Live = std::collections::HashSet<String>;

/// Every sub-expression of `e`, outermost first; lambda bodies are skipped.
fn visit<'e>(e: &'e Expr, f: &mut dyn FnMut(&'e Expr)) {
    fn block<'e>(b: &'e Block, f: &mut dyn FnMut(&'e Expr)) {
        for s in &b.stmts {
            match s {
                Stmt::Let { value, .. } | Stmt::LetPat { value, .. } => visit(value, f),
                Stmt::Assign { target, value, .. } => {
                    visit(target, f);
                    visit(value, f);
                }
                Stmt::Expr(e) | Stmt::Assert(e, _) => visit(e, f),
                Stmt::Return(e, _) => {
                    if let Some(e) = e {
                        visit(e, f)
                    }
                }
                Stmt::Break(_) | Stmt::Continue(_) => {}
                Stmt::While { cond, body } => {
                    visit(cond, f);
                    block(body, f);
                }
                Stmt::For { iter, body, .. } => {
                    visit(iter, f);
                    block(body, f);
                }
            }
        }
    }
    f(e);
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Ctor(_) | ExprKind::Var(_) => {}
        ExprKind::Lambda { .. } => {}
        ExprKind::Str(segs) => {
            for s in segs {
                if let StrSeg::Expr(x) = s {
                    visit(x, f);
                }
            }
        }
        ExprKind::Call { args, .. } => args.iter().for_each(|a| visit(&a.value, f)),
        ExprKind::CallValue(c, args) => {
            visit(c, f);
            args.iter().for_each(|a| visit(&a.value, f));
        }
        ExprKind::CtorCall { args, base, .. } => {
            args.iter().for_each(|a| visit(&a.value, f));
            if let Some(b) = base {
                visit(b, f);
            }
        }
        ExprKind::Take(b) | ExprKind::Field(b, _, _) | ExprKind::Unary(_, b) | ExprKind::Try(b) => visit(b, f),
        ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => {
            visit(a, f);
            visit(b, f);
        }
        ExprKind::If(c, t, el) => {
            visit(c, f);
            block(t, f);
            if let Some(el) = el {
                visit(el, f);
            }
        }
        ExprKind::Match(s, arms) => {
            visit(s, f);
            for a in arms {
                if let Some(g) = &a.guard {
                    visit(g, f);
                }
                visit(&a.body, f);
            }
        }
        ExprKind::List(items) | ExprKind::Tuple(items) => items.iter().for_each(|i| visit(i, f)),
        ExprKind::Block(b) => block(b, f),
    }
}

fn pat_names(p: &Pattern, out: &mut Vec<String>) {
    match &p.kind {
        PatKind::Bind(n) => out.push(n.clone()),
        PatKind::Variant(_, subs) | PatKind::Tuple(subs) => subs.iter().for_each(|s| pat_names(s, out)),
        _ => {}
    }
}

/// First pass, forward and scoped: which names can never be moved.
#[derive(Default)]
struct Scopes {
    visible: Vec<String>,
    blocked: Live,
}

impl Scopes {
    fn declare(&mut self, n: &str) {
        if self.visible.iter().any(|v| v == n) {
            self.blocked.insert(n.to_string());
        }
        self.visible.push(n.to_string());
    }

    fn mention(&mut self, n: &str) {
        if !self.visible.iter().any(|v| v == n) {
            self.blocked.insert(n.to_string());
        }
    }

    fn pat(&mut self, p: &Pattern) {
        let mut names = Vec::new();
        pat_names(p, &mut names);
        names.iter().for_each(|n| self.declare(n));
    }

    fn block(&mut self, b: &Block) {
        let mark = self.visible.len();
        for s in &b.stmts {
            match s {
                Stmt::Let { name, value, .. } => {
                    self.expr(value);
                    self.declare(name);
                }
                Stmt::LetPat { pat, value, .. } => {
                    self.expr(value);
                    self.pat(pat);
                }
                Stmt::Assign { target, value, .. } => {
                    self.expr(value);
                    self.expr(target);
                }
                Stmt::Expr(e) | Stmt::Assert(e, _) => self.expr(e),
                Stmt::Return(e, _) => {
                    if let Some(e) = e {
                        self.expr(e)
                    }
                }
                Stmt::Break(_) | Stmt::Continue(_) => {}
                Stmt::While { cond, body } => {
                    self.expr(cond);
                    self.block(body);
                }
                Stmt::For { pat, iter, body } => {
                    self.expr(iter);
                    let m = self.visible.len();
                    self.pat(pat);
                    self.block(body);
                    self.visible.truncate(m);
                }
            }
        }
        self.visible.truncate(mark);
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Ctor(_) => {}
            ExprKind::Var(n) => self.mention(n),
            ExprKind::Str(segs) => {
                for s in segs {
                    if let StrSeg::Expr(x) = s {
                        self.expr(x);
                    }
                }
            }
            ExprKind::Call { name, args, .. } => {
                args.iter().for_each(|a| self.expr(&a.value));
                self.mention(name);
            }
            ExprKind::CallValue(f, args) => {
                self.expr(f);
                args.iter().for_each(|a| self.expr(&a.value));
            }
            ExprKind::CtorCall { args, base, .. } => {
                args.iter().for_each(|a| self.expr(&a.value));
                if let Some(b) = base {
                    self.expr(b);
                }
            }
            ExprKind::Take(b) | ExprKind::Field(b, _, _) | ExprKind::Unary(_, b) | ExprKind::Try(b) => self.expr(b),
            ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => {
                self.expr(a);
                self.expr(b);
            }
            ExprKind::If(c, t, el) => {
                self.expr(c);
                self.block(t);
                if let Some(el) = el {
                    self.expr(el);
                }
            }
            ExprKind::Match(s, arms) => {
                self.expr(s);
                for a in arms {
                    let m = self.visible.len();
                    self.pat(&a.pat);
                    if let Some(g) = &a.guard {
                        self.expr(g);
                    }
                    self.expr(&a.body);
                    self.visible.truncate(m);
                }
            }
            ExprKind::List(items) | ExprKind::Tuple(items) => items.iter().for_each(|i| self.expr(i)),
            ExprKind::Block(b) => self.block(b),
            // Analysed on its own; here it only mentions names. A parameter
            // or inner variable named like one of ours blocks that name.
            ExprKind::Lambda { params, names, .. } => {
                for p in params {
                    if self.visible.iter().any(|v| *v == p.name) {
                        self.blocked.insert(p.name.clone());
                    }
                }
                names.iter().for_each(|n| self.mention(n));
            }
        }
    }
}

/// Second pass, backward: `live` holds what may still be read: `x` for a
/// whole variable, `x.f` for one field of a struct variable.
struct Liveness<'p> {
    /// Field names of every struct, to know what a struct update keeps.
    structs: &'p std::collections::HashMap<String, Vec<String>>,
    blocked: Live,
    /// For each enclosing loop: what is live after it, and at its head.
    loops: Vec<(Live, Live)>,
    /// Off while a loop is being iterated to its fixed point.
    mark: bool,
    /// Above zero inside something that only reads (a match guard, the
    /// target of an assignment), however deeply nested in blocks.
    hold: usize,
}

impl Liveness<'_> {
    fn block(&mut self, b: &mut Block, live: &mut Live) {
        for s in b.stmts.iter_mut().rev() {
            self.stmt(s, live);
        }
    }

    /// `n` gets a new value: neither it nor its fields are live before.
    fn kill(n: &str, live: &mut Live) {
        live.remove(n);
        live.retain(|k| !(k.len() > n.len() && k.starts_with(n) && k.as_bytes()[n.len()] == b'.'));
    }

    /// Is the place `p` (`x`, `x.f`, `x.f.g`), a part of it, or something
    /// it is a part of, still to be read?
    fn any_live(p: &str, live: &Live) -> bool {
        let within = |outer: &str, inner: &str| inner.len() > outer.len() && inner.starts_with(outer) && inner.as_bytes()[outer.len()] == b'.';
        live.contains(p) || live.iter().any(|k| within(p, k) || within(k, p))
    }

    /// `x.f.g` as a place: the variable it starts from and the whole path.
    fn path_of(e: &Expr) -> Option<(&str, String)> {
        match &e.kind {
            ExprKind::Var(n) => Some((n.as_str(), n.clone())),
            ExprKind::Field(b, f, _) => Self::path_of(b).map(|(root, p)| (root, format!("{p}.{f}"))),
            _ => None,
        }
    }

    fn kill_pat(p: &Pattern, live: &mut Live) {
        let mut names = Vec::new();
        pat_names(p, &mut names);
        for n in names {
            Self::kill(&n, live);
        }
    }

    fn can_move(&self, n: &str, take: bool) -> bool {
        take && self.hold == 0 && self.mark && !self.blocked.contains(n)
    }

    fn wrap_take(e: &mut Expr) {
        let span = e.span;
        let inner = std::mem::replace(e, Expr { kind: ExprKind::Bool(false), span });
        *e = Expr { kind: ExprKind::Take(Box::new(inner)), span };
    }

    fn stmt(&mut self, s: &mut Stmt, live: &mut Live) {
        match s {
            Stmt::Let { name, value, .. } => {
                Self::kill(name, live);
                self.expr(value, live, true);
            }
            Stmt::LetPat { pat, value, .. } => {
                Self::kill_pat(pat, live);
                self.expr(value, live, true);
            }
            Stmt::Assign { target, value, op } => {
                match (&target.kind, &op) {
                    // A plain overwrite: the old value is dead once the new one exists.
                    (ExprKind::Var(x), None) => Self::kill(x, live),
                    // `x.f.g = v` overwrites that field only; the structs on the
                    // way to it (`x`, `x.f`) must still be there to write into.
                    (ExprKind::Field(..), None) if Self::path_of(target).is_some() => {
                        let (_, path) = Self::path_of(target).unwrap();
                        Self::kill(&path, live);
                        let mut prefix = String::new();
                        let parts: Vec<&str> = path.split('.').collect();
                        for part in &parts[..parts.len() - 1] {
                            prefix.push_str(part);
                            prefix.push('.');
                            live.insert(prefix.clone());
                        }
                    }
                    // Whatever the target mentions stays alive through the statement.
                    _ => {
                        self.hold += 1;
                        self.expr(target, live, false);
                        self.hold -= 1;
                    }
                }
                self.expr(value, live, true);
            }
            Stmt::Expr(e) | Stmt::Assert(e, _) => self.expr(e, live, true),
            Stmt::Return(e, _) => {
                live.clear();
                if let Some(e) = e {
                    self.expr(e, live, true);
                }
            }
            Stmt::Break(_) => *live = self.loops.last().map(|l| l.0.clone()).unwrap_or_default(),
            Stmt::Continue(_) => *live = self.loops.last().map(|l| l.1.clone()).unwrap_or_default(),
            Stmt::While { cond, body } => {
                let after = live.clone();
                let mut head = after.clone();
                let saved = self.mark;
                self.mark = false;
                loop {
                    let l = self.while_round(cond, body, &after, &head);
                    if l.is_subset(&head) {
                        break;
                    }
                    head.extend(l);
                }
                self.mark = saved;
                *live = self.while_round(cond, body, &after, &head);
                live.extend(head);
            }
            Stmt::For { pat, iter, body } => {
                let after = live.clone();
                let mut head = after.clone();
                let saved = self.mark;
                self.mark = false;
                loop {
                    let l = self.for_round(pat, body, &after, &head);
                    if l.is_subset(&head) {
                        break;
                    }
                    head.extend(l);
                }
                self.mark = saved;
                *live = self.for_round(pat, body, &after, &head);
                live.extend(head);
                self.expr(iter, live, true);
            }
        }
    }

    /// Live at the head of a `while`, given what is live at the head.
    fn while_round(&mut self, cond: &mut Expr, body: &mut Block, after: &Live, head: &Live) -> Live {
        self.loops.push((after.clone(), head.clone()));
        let mut l = head.clone();
        self.block(body, &mut l);
        l.extend(after.iter().cloned());
        self.expr(cond, &mut l, true);
        self.loops.pop();
        l
    }

    fn for_round(&mut self, pat: &Pattern, body: &mut Block, after: &Live, head: &Live) -> Live {
        self.loops.push((after.clone(), head.clone()));
        let mut l = head.clone();
        self.block(body, &mut l);
        Self::kill_pat(pat, &mut l);
        l.extend(after.iter().cloned());
        self.loops.pop();
        l
    }

    fn args(&mut self, args: &mut [Arg], live: &mut Live, take: bool) {
        for a in args.iter_mut().rev() {
            self.expr(&mut a.value, live, take);
        }
    }

    fn expr(&mut self, e: &mut Expr, live: &mut Live, take: bool) {
        // One field of a variable (`x.f`, `x.f.g`): moved out when neither
        // it, nor a part of it, nor anything it is part of is read again.
        if matches!(e.kind, ExprKind::Field(..)) {
            if let Some((root, key)) = Self::path_of(e).map(|(r, k)| (r.to_string(), k)) {
                let can = self.can_move(&root, take);
                let whole = can && !Self::any_live(&root, live);
                let movable = can && !Self::any_live(&key, live);
                live.insert(key);
                if whole {
                    // Nothing of the variable is read again: it gives up the
                    // whole struct, not just this field.
                    fn root_of(e: &mut Expr) -> &mut Expr {
                        if matches!(e.kind, ExprKind::Field(..)) {
                            let ExprKind::Field(b, _, _) = &mut e.kind else { unreachable!() };
                            root_of(b)
                        } else {
                            e
                        }
                    }
                    Self::wrap_take(root_of(e));
                } else if movable {
                    Self::wrap_take(e);
                }
                return;
            }
        }
        match &mut e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Ctor(_) => {}
            ExprKind::Var(n) => {
                let last = !Self::any_live(n, live);
                live.insert(n.clone());
                if last && self.can_move(n, take) {
                    Self::wrap_take(e);
                }
            }
            ExprKind::Str(segs) => {
                for s in segs.iter_mut().rev() {
                    if let StrSeg::Expr(x) = s {
                        self.expr(x, live, take);
                    }
                }
            }
            ExprKind::Call { name, args, .. } => {
                // The name may be a local variable holding a function; it is
                // looked up after the arguments are evaluated.
                live.insert(name.clone());
                self.args(args, live, take);
            }
            ExprKind::CallValue(f, args) => {
                self.args(args, live, take);
                self.expr(f, live, take);
            }
            ExprKind::CtorCall { name, args, base, .. } => {
                if let Some(b) = base {
                    // The base is evaluated after the new field values, and
                    // only its other fields are kept: the replaced ones are
                    // dead here, so the values computed from them may move.
                    match (Self::path_of(b).map(|(r, k)| (r.to_string(), k)), self.structs.get(name.as_str())) {
                        (Some((root, bn)), Some(fields)) => {
                            let last = !Self::any_live(&bn, live);
                            // The struct itself is needed (even if every field
                            // is replaced): `x.` keeps the variable from moving
                            // as a whole without keeping any one field.
                            live.insert(format!("{bn}."));
                            for f in fields {
                                if !args.iter().any(|a| a.name.as_ref().is_some_and(|(n, _)| n == f)) {
                                    live.insert(format!("{bn}.{f}"));
                                }
                            }
                            if last && self.can_move(&root, take) {
                                Self::wrap_take(b);
                            }
                        }
                        _ => self.expr(b, live, take),
                    }
                }
                self.args(args, live, take);
            }
            // Already a move (`x = f(x)`): its names are simply read.
            ExprKind::Take(inner) => {
                self.hold += 1;
                self.expr(inner, live, false);
                self.hold -= 1;
            }
            ExprKind::Field(b, _, _) | ExprKind::Unary(_, b) | ExprKind::Try(b) => self.expr(b, live, take),
            ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => {
                self.expr(b, live, take);
                self.expr(a, live, take);
            }
            ExprKind::If(c, t, el) => {
                let mut lt = live.clone();
                self.block(t, &mut lt);
                if let Some(el) = el {
                    self.expr(el, live, take);
                }
                live.extend(lt);
                self.expr(c, live, take);
            }
            ExprKind::Match(s, arms) => {
                let after = live.clone();
                let mut all = Live::new();
                for a in arms.iter_mut() {
                    let mut l = after.clone();
                    self.expr(&mut a.body, &mut l, take);
                    if let Some(g) = &mut a.guard {
                        // A guard may fail and hand over to a later arm: it reads, never moves.
                        self.hold += 1;
                        self.expr(g, &mut l, false);
                        self.hold -= 1;
                    }
                    Self::kill_pat(&a.pat, &mut l);
                    all.extend(l);
                }
                *live = all;
                self.expr(s, live, take);
            }
            ExprKind::List(items) | ExprKind::Tuple(items) => {
                for i in items.iter_mut().rev() {
                    self.expr(i, live, take);
                }
            }
            ExprKind::Block(b) => self.block(b, live),
            ExprKind::Lambda { params, body, names } => {
                // Creating the lambda copies what it mentions.
                live.extend(names.iter().cloned());
                if self.mark {
                    let ps: Vec<String> = params.iter().map(|p| p.name.clone()).collect();
                    let mut sc = Scopes::default();
                    ps.iter().for_each(|p| sc.declare(p));
                    sc.expr(body);
                    let mut inner = Liveness { structs: self.structs, blocked: sc.blocked, loops: Vec::new(), mark: true, hold: 0 };
                    inner.expr(body, &mut Live::new(), true);
                }
            }
        }
    }
}

fn mark_body(structs: &std::collections::HashMap<String, Vec<String>>, params: &[Param], ensures: &[Expr], body: &mut Block) {
    let mut sc = Scopes::default();
    params.iter().for_each(|p| sc.declare(&p.name));
    sc.block(body);
    // `ensures` clauses read the parameters after the body has run.
    for e in ensures {
        visit(e, &mut |x| match &x.kind {
            ExprKind::Var(n) | ExprKind::Call { name: n, .. } => {
                sc.blocked.insert(n.clone());
            }
            ExprKind::Lambda { names, .. } => sc.blocked.extend(names.iter().cloned()),
            _ => {}
        });
    }
    let mut lv = Liveness { structs, blocked: sc.blocked, loops: Vec::new(), mark: true, hold: 0 };
    lv.block(body, &mut Live::new());
}

/// Insert last-use moves into every function and test. Run after type
/// checking, so diagnostics always see the program as written.
pub fn mark_last_uses(prog: &mut Program) {
    let structs: std::collections::HashMap<String, Vec<String>> = prog
        .items
        .iter()
        .filter_map(|i| match i {
            Item::Struct(d) => Some((d.name.clone(), d.fields.iter().map(|f| f.0.clone()).collect())),
            _ => None,
        })
        .collect();
    for item in &mut prog.items {
        match item {
            Item::Fn(f) if !f.broken => mark_body(&structs, &f.params, &f.ensures, &mut f.body),
            Item::Test(t) => mark_body(&structs, &[], &[], &mut t.body),
            _ => {}
        }
    }
}
