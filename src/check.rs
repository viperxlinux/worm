//! Static checker: types (with generics and function types), effects,
//! exhaustiveness, mutability, unused Results.
//! It reports every problem it can find in one pass; `Type::Hole` stands for
//! "unknown / already reported" so one mistake does not cascade.

use crate::ast::*;
use crate::diag::{suggest, Diag, Span};
use crate::parser::type_alias_hint;
use std::collections::HashMap;
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum Type {
    Int,
    Float,
    Bool,
    Str,
    Unit,
    List(Box<Type>),
    Opt(Box<Type>),
    Res(Box<Type>, Box<Type>),
    Map(Box<Type>, Box<Type>),
    Tuple(Vec<Type>),
    Struct(String, Vec<Type>),
    Enum(String, Vec<Type>),
    /// Parameters, return type, effects performed when called.
    Fn(Vec<Type>, Box<Type>, Vec<String>),
    /// A type parameter seen from inside its generic function (`T`).
    Var(String),
    /// Unknown: compatible with every type.
    Hole,
    /// Inference variable while checking one call or constructor.
    Param(usize),
}

fn fmt_args(f: &mut fmt::Formatter<'_>, args: &[Type]) -> fmt::Result {
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            write!(f, ", ")?;
        }
        write!(f, "{a}")?;
    }
    Ok(())
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Int => write!(f, "Int"),
            Type::Float => write!(f, "Float"),
            Type::Bool => write!(f, "Bool"),
            Type::Str => write!(f, "Str"),
            Type::Unit => write!(f, "Unit"),
            Type::List(t) => write!(f, "List[{t}]"),
            Type::Opt(t) => write!(f, "Option[{t}]"),
            Type::Res(t, e) => write!(f, "Result[{t}, {e}]"),
            Type::Map(k, v) => write!(f, "Map[{k}, {v}]"),
            Type::Tuple(ts) => {
                write!(f, "(")?;
                fmt_args(f, ts)?;
                write!(f, ")")
            }
            Type::Struct(n, args) | Type::Enum(n, args) => {
                write!(f, "{n}")?;
                if !args.is_empty() {
                    write!(f, "[")?;
                    fmt_args(f, args)?;
                    write!(f, "]")?;
                }
                Ok(())
            }
            Type::Fn(ps, r, effs) => {
                write!(f, "Fn(")?;
                fmt_args(f, ps)?;
                // Parenthesise a returned function type that has effects, so
                // it is clear which arrow each `!` belongs to.
                match &**r {
                    Type::Fn(_, _, inner) if !inner.is_empty() || !effs.is_empty() => write!(f, ") -> ({r})")?,
                    _ => write!(f, ") -> {r}")?,
                }
                if !effs.is_empty() {
                    write!(f, " ! {}", effs.join(", "))?;
                }
                Ok(())
            }
            Type::Var(n) => write!(f, "{n}"),
            Type::Hole => write!(f, "_"),
            Type::Param(_) => write!(f, "_"),
        }
    }
}

fn list(t: Type) -> Type {
    Type::List(Box::new(t))
}
fn opt(t: Type) -> Type {
    Type::Opt(Box::new(t))
}
fn res(t: Type, e: Type) -> Type {
    Type::Res(Box::new(t), Box::new(e))
}
fn map_of(k: Type, v: Type) -> Type {
    Type::Map(Box::new(k), Box::new(v))
}
/// A callback that may have any effects; the caller then has them too.
fn efunc(ps: Vec<Type>, r: Type) -> Type {
    Type::Fn(ps, Box::new(r), vec!["e".to_string()])
}

/// Effect variables are single lowercase letters: `Fn(T) -> U ! e`.
pub fn is_evar(e: &str) -> bool {
    e.len() == 1 && e.as_bytes()[0].is_ascii_lowercase()
}

/// Marks "any effects accepted" in the parameter type of a call being checked.
const ANY_EFFECT: &str = "*";

/// The parameter type `p` as seen by a caller: where a function type has an
/// effect variable, any effects are accepted. Only where the value flows
/// *into* the callee: not in the parameters of a function type.
fn open_effects(p: &Type) -> Type {
    match p {
        Type::Fn(ps, r, effs) => {
            let mut effs = effs.clone();
            if effs.iter().any(|e| is_evar(e)) {
                effs.push(ANY_EFFECT.to_string());
            }
            Type::Fn(ps.clone(), Box::new(open_effects(r)), effs)
        }
        Type::List(x) => list(open_effects(x)),
        Type::Opt(x) => opt(open_effects(x)),
        Type::Res(a, b) => res(open_effects(a), open_effects(b)),
        Type::Tuple(xs) => Type::Tuple(xs.iter().map(open_effects).collect()),
        other => other.clone(),
    }
}

/// What the effect variables of parameter type `p` stand for, given the
/// type `a` of the argument.
fn bind_effects(p: &Type, a: &Type, out: &mut Vec<(String, Vec<String>)>) {
    match (p, a) {
        (Type::Fn(_, r1, e1), Type::Fn(_, r2, e2)) => {
            for v in e1.iter().filter(|e| is_evar(e)) {
                // Everything the argument does beyond the effects named outright.
                let extra: Vec<String> = e2.iter().filter(|e| is_evar(e) || !e1.contains(e)).cloned().collect();
                match out.iter_mut().find(|(n, _)| n == v) {
                    Some((_, list)) => extra.into_iter().for_each(|e| {
                        if !list.contains(&e) {
                            list.push(e)
                        }
                    }),
                    None => out.push((v.clone(), extra)),
                }
            }
            bind_effects(r1, r2, out);
        }
        (Type::List(x), Type::List(y)) | (Type::Opt(x), Type::Opt(y)) => bind_effects(x, y, out),
        (Type::Res(x1, x2), Type::Res(y1, y2)) => {
            bind_effects(x1, y1, out);
            bind_effects(x2, y2, out);
        }
        (Type::Tuple(xs), Type::Tuple(ys)) => xs.iter().zip(ys).for_each(|(x, y)| bind_effects(x, y, out)),
        _ => {}
    }
}

/// Replace effect variables by what they were bound to (nothing if unbound).
fn subst_effect_list(effs: &[String], binds: &[(String, Vec<String>)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in effs {
        let each: Vec<String> = if is_evar(e) {
            binds.iter().find(|(n, _)| n == e).map(|(_, l)| l.clone()).unwrap_or_default()
        } else {
            vec![e.clone()]
        };
        for x in each {
            if !out.contains(&x) {
                out.push(x);
            }
        }
    }
    out
}

fn subst_effects(t: &Type, binds: &[(String, Vec<String>)]) -> Type {
    let all = |ts: &[Type]| ts.iter().map(|x| subst_effects(x, binds)).collect::<Vec<_>>();
    match t {
        Type::Fn(ps, r, effs) => Type::Fn(all(ps), Box::new(subst_effects(r, binds)), subst_effect_list(effs, binds)),
        Type::List(x) => list(subst_effects(x, binds)),
        Type::Opt(x) => opt(subst_effects(x, binds)),
        Type::Res(a, b) => res(subst_effects(a, binds), subst_effects(b, binds)),
        Type::Map(a, b) => map_of(subst_effects(a, binds), subst_effects(b, binds)),
        Type::Tuple(xs) => Type::Tuple(all(xs)),
        Type::Struct(n, xs) => Type::Struct(n.clone(), all(xs)),
        Type::Enum(n, xs) => Type::Enum(n.clone(), all(xs)),
        other => other.clone(),
    }
}

fn join_all(a: &[Type], b: &[Type], co: bool) -> Option<Vec<Type>> {
    if a.len() != b.len() {
        return None;
    }
    a.iter().zip(b).map(|(x, y)| join_v(x, y, co)).collect()
}

thread_local! {
    /// For each generic struct/enum of the program being checked: which type
    /// parameters are only ever *read out* of a value (never the parameter of
    /// a stored function). Only those may differ in effects.
    static COVARIANT: std::cell::RefCell<HashMap<String, Vec<bool>>> = std::cell::RefCell::new(HashMap::new());
}

fn covariant(name: &str, i: usize) -> bool {
    COVARIANT.with(|c| c.borrow().get(name).and_then(|v| v.get(i).copied()).unwrap_or(false))
}

/// Type arguments of one generic type: free to differ in effects where the
/// parameter is covariant, exactly equal effects elsewhere.
fn targs_agree(name: &str, a: &[Type], b: &[Type]) -> bool {
    a.iter().zip(b).enumerate().all(|(i, (x, y))| covariant(name, i) || same_effects(x, y))
}

/// Does the type parameter `p` occur in `t` anywhere but in a position that
/// is only read (`pos`)?
fn occurs_unsafe(t: &Type, p: &str, pos: bool, cov: &HashMap<String, Vec<bool>>) -> bool {
    let rec = |x: &Type, pos: bool| occurs_unsafe(x, p, pos, cov);
    match t {
        Type::Var(n) => n == p && !pos,
        Type::List(x) | Type::Opt(x) => rec(x, pos),
        Type::Res(a, b) | Type::Map(a, b) => rec(a, pos) || rec(b, pos),
        Type::Tuple(args) => args.iter().any(|a| rec(a, pos)),
        Type::Fn(ps, r, _) => ps.iter().any(|a| rec(a, !pos)) || rec(r, pos),
        Type::Struct(n, args) | Type::Enum(n, args) => args.iter().enumerate().any(|(j, a)| {
            if cov.get(n).and_then(|v| v.get(j).copied()).unwrap_or(false) {
                rec(a, pos)
            } else {
                any_ty(a, &|x| matches!(x, Type::Var(n) if n == p))
            }
        }),
        _ => false,
    }
}

/// The type both `a` and `b` can be used as (for `if` branches, list
/// elements, ...), or None if they are different types.
fn join(a: &Type, b: &Type) -> Option<Type> {
    join_v(a, b, true)
}

/// `co` is false inside the parameters of a function type, where the
/// direction turns around: a function that can stand for both `a` and `b`
/// has all their effects, but may only be *given* what both accept.
fn join_v(a: &Type, b: &Type, co: bool) -> Option<Type> {
    Some(match (a, b) {
        (Type::Hole, t) | (t, Type::Hole) => t.clone(),
        (Type::List(x), Type::List(y)) => list(join_v(x, y, co)?),
        (Type::Opt(x), Type::Opt(y)) => opt(join_v(x, y, co)?),
        (Type::Res(a1, a2), Type::Res(b1, b2)) => res(join_v(a1, b1, co)?, join_v(a2, b2, co)?),
        (Type::Map(a1, a2), Type::Map(b1, b2)) => map_of(join_v(a1, b1, co)?, join_v(a2, b2, co)?),
        (Type::Tuple(a1), Type::Tuple(a2)) => Type::Tuple(join_all(a1, a2, co)?),
        // The arguments of your own generic types must agree exactly on
        // effects: a type parameter may sit in a function-parameter position
        // inside the declaration (`struct Sink[T] { put: Fn(T) -> Int }`).
        (Type::Struct(n1, a1), Type::Struct(n2, a2)) if n1 == n2 && targs_agree(n1, a1, a2) => {
            Type::Struct(n1.clone(), join_all(a1, a2, co)?)
        }
        (Type::Enum(n1, a1), Type::Enum(n2, a2)) if n1 == n2 && targs_agree(n1, a1, a2) => {
            Type::Enum(n1.clone(), join_all(a1, a2, co)?)
        }
        (Type::Fn(p1, r1, e1), Type::Fn(p2, r2, e2)) => {
            let effs: Vec<String> = if co {
                let mut all = e1.clone();
                all.extend(e2.iter().filter(|e| !e1.contains(e)).cloned());
                all
            } else {
                e1.iter().filter(|e| e2.contains(e)).cloned().collect()
            };
            Type::Fn(join_all(p1, p2, !co)?, Box::new(join_v(r1, r2, co)?), effs)
        }
        _ if a == b => a.clone(),
        _ => return None,
    })
}

/// A function value may be used where a function with *more* effects is
/// expected, never the other way round.
fn effects_fit(expected: &Type, actual: &Type) -> bool {
    match (expected, actual) {
        (Type::Fn(p1, r1, e1), Type::Fn(p2, r2, e2)) => {
            (e1.iter().any(|e| e == ANY_EFFECT) || e2.iter().all(|e| e1.contains(e)))
                && effects_fit(r1, r2)
                && p1.iter().zip(p2).all(|(x, y)| effects_fit(y, x))
        }
        (Type::List(x), Type::List(y)) | (Type::Opt(x), Type::Opt(y)) => effects_fit(x, y),
        (Type::Res(a1, a2), Type::Res(b1, b2)) | (Type::Map(a1, a2), Type::Map(b1, b2)) => {
            effects_fit(a1, b1) && effects_fit(a2, b2)
        }
        (Type::Struct(n, a1), Type::Struct(_, a2)) | (Type::Enum(n, a1), Type::Enum(_, a2)) => {
            a1.iter().zip(a2).enumerate().all(|(i, (x, y))| if covariant(n, i) { effects_fit(x, y) } else { same_effects(x, y) })
        }
        (Type::Tuple(a1), Type::Tuple(a2)) => a1.iter().zip(a2).all(|(x, y)| effects_fit(x, y)),
        _ => true,
    }
}

fn compatible(expected: &Type, actual: &Type) -> bool {
    join(expected, actual).is_some() && effects_fit(expected, actual)
}

fn any_ty(t: &Type, f: &impl Fn(&Type) -> bool) -> bool {
    if f(t) {
        return true;
    }
    match t {
        Type::List(x) | Type::Opt(x) => any_ty(x, f),
        Type::Res(a, b) | Type::Map(a, b) => any_ty(a, f) || any_ty(b, f),
        Type::Struct(_, args) | Type::Enum(_, args) | Type::Tuple(args) => args.iter().any(|a| any_ty(a, f)),
        Type::Fn(ps, r, _) => ps.iter().any(|a| any_ty(a, f)) || any_ty(r, f),
        _ => false,
    }
}

fn has_hole(t: &Type) -> bool {
    any_ty(t, &|x| matches!(x, Type::Hole))
}

/// Rebuild a type, replacing every leaf for which `f` returns `Some`.
fn map_ty(t: &Type, f: &impl Fn(&Type) -> Option<Type>) -> Type {
    if let Some(r) = f(t) {
        return r;
    }
    let all = |ts: &[Type]| ts.iter().map(|x| map_ty(x, f)).collect::<Vec<_>>();
    match t {
        Type::List(x) => list(map_ty(x, f)),
        Type::Opt(x) => opt(map_ty(x, f)),
        Type::Res(a, b) => res(map_ty(a, f), map_ty(b, f)),
        Type::Map(a, b) => map_of(map_ty(a, f), map_ty(b, f)),
        Type::Tuple(args) => Type::Tuple(all(args)),
        Type::Struct(n, args) => Type::Struct(n.clone(), all(args)),
        Type::Enum(n, args) => Type::Enum(n.clone(), all(args)),
        Type::Fn(ps, r, e) => Type::Fn(all(ps), Box::new(map_ty(r, f)), e.clone()),
        other => other.clone(),
    }
}

type Binds = Vec<Option<Type>>;

/// Replace inference variables with what was inferred (`Hole` if nothing).
fn subst(t: &Type, binds: &Binds) -> Type {
    map_ty(t, &|x| match x {
        Type::Param(i) => Some(binds.get(*i).cloned().flatten().unwrap_or(Type::Hole)),
        _ => None,
    })
}

/// Turn the type parameters of a declaration into fresh inference variables.
fn inst(t: &Type, tparams: &[String]) -> Type {
    map_ty(t, &|x| match x {
        Type::Var(n) => tparams.iter().position(|p| p == n).map(Type::Param),
        _ => None,
    })
}

/// Replace the type parameters of a declaration with concrete arguments.
fn subst_vars(t: &Type, tparams: &[String], args: &[Type]) -> Type {
    map_ty(t, &|x| match x {
        Type::Var(n) => tparams.iter().position(|p| p == n).map(|i| args.get(i).cloned().unwrap_or(Type::Hole)),
        _ => None,
    })
}

/// Do the function types inside `a` and `b` declare exactly the same effects?
fn same_effects(a: &Type, b: &Type) -> bool {
    let all = |x: &[Type], y: &[Type]| x.len() != y.len() || x.iter().zip(y).all(|(p, q)| same_effects(p, q));
    match (a, b) {
        (Type::Fn(p1, r1, e1), Type::Fn(p2, r2, e2)) => {
            e1.len() == e2.len() && e1.iter().all(|e| e2.contains(e)) && all(p1, p2) && same_effects(r1, r2)
        }
        (Type::List(x), Type::List(y)) | (Type::Opt(x), Type::Opt(y)) => same_effects(x, y),
        (Type::Res(x1, x2), Type::Res(y1, y2)) | (Type::Map(x1, x2), Type::Map(y1, y2)) => {
            same_effects(x1, y1) && same_effects(x2, y2)
        }
        (Type::Struct(_, x), Type::Struct(_, y)) | (Type::Enum(_, x), Type::Enum(_, y)) | (Type::Tuple(x), Type::Tuple(y)) => {
            all(x, y)
        }
        _ => true,
    }
}

fn unify_all(p: &[Type], a: &[Type], binds: &mut Binds, co: bool) -> bool {
    p.len() == a.len() && p.iter().zip(a).all(|(x, y)| unify_v(x, y, binds, co))
}

fn unify(p: &Type, a: &Type, binds: &mut Binds) -> bool {
    unify_v(p, a, binds, true)
}

/// `co` is false inside the parameters of a function type, where what is
/// given must accept *more* than what is expected, not less.
fn unify_v(p: &Type, a: &Type, binds: &mut Binds, co: bool) -> bool {
    match (p, a) {
        (Type::Param(i), _) => match binds[*i].clone() {
            None => {
                binds[*i] = Some(a.clone());
                true
            }
            // Still partly unknown: fill it in, but only with the very same effects.
            Some(t) if has_hole(&t) => {
                same_effects(&t, a)
                    && match join(&t, a) {
                        Some(j) => {
                            binds[*i] = Some(j);
                            true
                        }
                        None => false,
                    }
            }
            // The first use fixed what the type parameter means (effects of
            // function types included). A later value must be usable as
            // that: a pure function where an effectful one is meant is
            // fine, never the reverse.
            Some(t) => join(&t, a).is_some() && if co { effects_fit(&t, a) } else { effects_fit(a, &t) },
        },
        (_, Type::Hole) => true,
        (Type::List(x), Type::List(y)) | (Type::Opt(x), Type::Opt(y)) => unify_v(x, y, binds, co),
        (Type::Res(x1, x2), Type::Res(y1, y2)) | (Type::Map(x1, x2), Type::Map(y1, y2)) => {
            unify_v(x1, y1, binds, co) && unify_v(x2, y2, binds, co)
        }
        // Both directions: the arguments of a generic type must agree exactly.
        (Type::Struct(n1, a1), Type::Struct(n2, a2)) | (Type::Enum(n1, a1), Type::Enum(n2, a2)) if n1 == n2 => {
            a1.len() == a2.len()
                && a1.iter().zip(a2).enumerate().all(|(i, (x, y))| {
                    unify_v(x, y, binds, co) && (covariant(n1, i) || unify_v(x, y, binds, !co))
                })
        }
        (Type::Tuple(a1), Type::Tuple(a2)) => unify_all(a1, a2, binds, co),
        (Type::Fn(p1, r1, e1), Type::Fn(p2, r2, e2)) => {
            // Parameters go the other way: the function given must accept
            // everything the expected one may be called with.
            let (want, got) = if co { (e1, e2) } else { (e2, e1) };
            unify_all(p1, p2, binds, !co)
                && unify_v(r1, r2, binds, co)
                && (want.iter().any(|e| e == ANY_EFFECT) || got.iter().all(|e| want.contains(e)))
        }
        _ => join(p, a).is_some() && if co { effects_fit(p, a) } else { effects_fit(a, p) },
    }
}

pub const EFFECTS: &[&str] = &["io", "fs", "env", "net", "time", "rand"];

pub const BUILTINS: &[&str] = &[
    "print", "eprint", "read_line", "read_file", "write_file", "args", "len", "push", "slice", "range", "str",
    "parse_int", "parse_float", "to_float", "to_int", "split", "join", "trim", "contains",
    "starts_with", "ends_with", "replace", "upper", "lower", "substr", "chars", "unwrap_or", "is_some",
    "is_none", "is_ok", "is_err", "panic", "abs", "min", "max", "sqrt", "pow", "floor", "round", "map",
    "filter", "fold", "any", "all", "find", "sort", "sort_by", "reverse", "concat", "get", "insert",
    "remove", "has", "keys", "values", "entries", "first", "last", "pop", "enumerate", "zip", "is_digit",
    "is_alpha", "is_space", "ord", "chr", "map_err", "ok_or", "fmt_float", "pad_left", "pad_right", "ok", "index_of",
    "update", "trim_start", "trim_end", "repeat",
];

/// Built-ins that return a changed copy of their first argument; calling
/// one and dropping the result is almost always a bug.
const RETURNS_COPY: &[&str] = &["push", "pop", "insert", "remove", "update", "concat", "reverse", "sort", "sort_by", "slice"];

/// Built-ins whose type parameter must be orderable (Int, Float or Str).
const ORDERED: &[&str] = &["sort", "min", "max"];

type Sig = (Vec<Type>, Type, &'static [&'static str]);

fn sig(params: Vec<Type>, ret: Type, effects: &'static [&'static str]) -> Option<Sig> {
    Some((params, ret, effects))
}

/// Signatures of built-in functions (`len` is handled separately: it is
/// overloaded for `List[T]`, `Str` and `Map[K, V]`).
pub fn builtin_sig(name: &str) -> Option<Sig> {
    use Type::*;
    let a = || Param(0);
    let b = || Param(1);
    let m = || map_of(Param(0), Param(1));
    match name {
        "print" | "eprint" => sig(vec![a()], Unit, &["io"]),
        "read_line" => sig(vec![], opt(Str), &["io"]),
        "read_file" => sig(vec![Str], res(Str, Str), &["fs"]),
        "write_file" => sig(vec![Str, Str], res(Unit, Str), &["fs"]),
        "args" => sig(vec![], list(Str), &["env"]),
        "push" => sig(vec![list(a()), a()], list(a()), &[]),
        "slice" => sig(vec![list(a()), Int, Int], list(a()), &[]),
        "reverse" => sig(vec![list(a())], list(a()), &[]),
        "concat" => sig(vec![list(a()), list(a())], list(a()), &[]),
        "range" => sig(vec![Int, Int], list(Int), &[]),
        "str" => sig(vec![a()], Str, &[]),
        "parse_int" => sig(vec![Str], res(Int, Str), &[]),
        "parse_float" => sig(vec![Str], res(Float, Str), &[]),
        "to_float" => sig(vec![Int], Float, &[]),
        "to_int" => sig(vec![Float], Int, &[]),
        "split" => sig(vec![Str, Str], list(Str), &[]),
        "join" => sig(vec![list(Str), Str], Str, &[]),
        "trim" | "trim_start" | "trim_end" | "upper" | "lower" => sig(vec![Str], Str, &[]),
        "repeat" => sig(vec![Str, Int], Str, &[]),
        "contains" | "starts_with" | "ends_with" => sig(vec![Str, Str], Bool, &[]),
        "replace" => sig(vec![Str, Str, Str], Str, &[]),
        "substr" => sig(vec![Str, Int, Int], Str, &[]),
        "chars" => sig(vec![Str], list(Str), &[]),
        "unwrap_or" => sig(vec![opt(a()), a()], a(), &[]),
        "is_some" | "is_none" => sig(vec![opt(a())], Bool, &[]),
        "is_ok" | "is_err" => sig(vec![res(a(), b())], Bool, &[]),
        "panic" => sig(vec![Str], Hole, &[]),
        "abs" => sig(vec![a()], a(), &[]),
        "ok" => sig(vec![res(a(), b())], opt(a()), &[]),
        "index_of" => sig(vec![Str, Str], opt(Int), &[]),
        "fmt_float" => sig(vec![Float, Int], Str, &[]),
        "pad_left" | "pad_right" => sig(vec![Str, Int, Str], Str, &[]),
        "min" | "max" => sig(vec![a(), a()], a(), &[]),
        "sqrt" | "floor" | "round" => sig(vec![Float], Float, &[]),
        "pow" => sig(vec![Float, Float], Float, &[]),
        "map" => sig(vec![list(a()), efunc(vec![a()], b())], list(b()), &["e"]),
        "filter" => sig(vec![list(a()), efunc(vec![a()], Bool)], list(a()), &["e"]),
        "fold" => sig(vec![list(a()), b(), efunc(vec![b(), a()], b())], b(), &["e"]),
        "any" | "all" => sig(vec![list(a()), efunc(vec![a()], Bool)], Bool, &["e"]),
        "find" => sig(vec![list(a()), efunc(vec![a()], Bool)], opt(a()), &["e"]),
        "sort" => sig(vec![list(a())], list(a()), &[]),
        "sort_by" => sig(vec![list(a()), efunc(vec![a(), a()], Bool)], list(a()), &["e"]),
        "get" => sig(vec![m(), a()], opt(b()), &[]),
        "insert" => sig(vec![m(), a(), b()], m(), &[]),
        "update" => sig(vec![m(), a(), b(), efunc(vec![b()], b())], m(), &["e"]),
        "remove" => sig(vec![m(), a()], m(), &[]),
        "has" => sig(vec![m(), a()], Bool, &[]),
        "keys" => sig(vec![m()], list(a()), &[]),
        "values" => sig(vec![m()], list(b()), &[]),
        "entries" => sig(vec![m()], list(Tuple(vec![a(), b()])), &[]),
        "first" | "last" => sig(vec![list(a())], opt(a()), &[]),
        "pop" => sig(vec![list(a())], list(a()), &[]),
        "enumerate" => sig(vec![list(a())], list(Tuple(vec![Int, a()])), &[]),
        "zip" => sig(vec![list(a()), list(b())], list(Tuple(vec![a(), b()])), &[]),
        "is_digit" | "is_alpha" | "is_space" => sig(vec![Str], Bool, &[]),
        "ord" => sig(vec![Str], Int, &[]),
        "chr" => sig(vec![Int], Str, &[]),
        "map_err" => sig(vec![res(a(), b()), efunc(vec![b()], Param(2))], res(a(), Param(2)), &["e"]),
        "ok_or" => sig(vec![opt(a()), b()], res(a(), b()), &[]),
        _ => None,
    }
}

#[derive(Clone)]
pub struct FnSig {
    pub tparams: Vec<String>,
    pub params: Vec<(String, Type)>,
    pub ret: Type,
    pub effects: Vec<String>,
    pub is_const: bool,
}

#[derive(Clone, Default)]
struct StructDef {
    tparams: Vec<String>,
    fields: Vec<(String, Type)>,
}

#[derive(Clone, Default)]
struct EnumDef {
    tparams: Vec<String>,
    variants: Vec<(String, Vec<Type>)>,
}

struct Ctx {
    name: String,
    is_test: bool,
    ret: Type,
    effects: Vec<String>,
    sig_end: usize,
    has_effects: bool,
    reported: Vec<String>,
    /// Set while checking a `requires` / `ensures` clause.
    contract: Option<&'static str>,
    loop_depth: usize,
    /// Inside a lambda: index of the first scope that belongs to it.
    lambda_base: Option<usize>,
    /// Inside a lambda: effects its body performs.
    lambda_used: Vec<String>,
}

impl Ctx {
    fn new(name: &str, is_test: bool, ret: Type, effects: Vec<String>, sig_end: usize, has_effects: bool) -> Ctx {
        Ctx {
            name: name.to_string(),
            is_test,
            ret,
            effects,
            sig_end,
            has_effects,
            reported: vec![],
            contract: None,
            loop_depth: 0,
            lambda_base: None,
            lambda_used: vec![],
        }
    }
}

pub struct CheckResult {
    pub diags: Vec<Diag>,
    pub main_effects: Option<Vec<String>>,
}

struct Var {
    ty: Type,
    mutable: bool,
    /// Position of the `let` keyword, so "make it mutable" can be a fix.
    kw: Option<Span>,
    /// Where a `let`/`var` introduced the name (None for parameters and
    /// pattern bindings), and whether anything has read it since.
    decl: Option<Span>,
    used: std::cell::Cell<bool>,
}

struct Checker {
    /// Top-level names each function or constant mentions (for constants
    /// that depend on themselves).
    refs: HashMap<String, Vec<String>>,
    /// Is the body being checked the value of a constant?
    in_const: bool,
    /// End of the root file in the joined source; imported files follow it.
    root_end: usize,
    /// Are effect variables (`! e`) allowed where types are being resolved?
    evars_ok: bool,
    /// What the effect variables of the last checked call stand for.
    ebinds: Vec<(String, Vec<String>)>,
    /// Is the call being checked one to a named function (not a value)?
    open_call: bool,
    /// Type arguments already known for the next `apply` (from an expected type).
    pre_binds: Option<Binds>,
    /// Number of diagnostics when the current function started.
    fn_diags: usize,
    src: String,
    /// See `FnDecl::ret_fn`, for the function being checked.
    ret_fn: Option<Span>,
    structs: HashMap<String, StructDef>,
    enums: HashMap<String, EnumDef>,
    variants: HashMap<String, (String, usize)>,
    fns: HashMap<String, FnSig>,
    diags: Vec<Diag>,
    scopes: Vec<HashMap<String, Var>>,
    /// Type parameters visible while resolving type expressions.
    tparams: Vec<String>,
    /// Do pattern bindings currently being declared come from a `var`?
    bind_mut: bool,
    ctx: Ctx,
}

/// A name without the file tag of a private declaration.
fn plain(name: &str) -> &str {
    name.split(crate::diag::PRIVATE_MARK).next().unwrap_or(name)
}

const RESERVED: &[&str] = &[
    "Int", "Float", "Bool", "Str", "Unit", "List", "Option", "Result", "Map", "Fn", "Some", "None", "Ok",
    "Err",
];
const BUILTIN_TYPES: usize = 10;

pub fn check(prog: &Program, src: &str, root_end: usize) -> CheckResult {
    let mut c = Checker {
        refs: HashMap::new(),
        in_const: false,
        src: src.to_string(),
        root_end,
        evars_ok: false,
        ebinds: Vec::new(),
        open_call: false,
            pre_binds: None,
        fn_diags: 0,
        ret_fn: None,
        structs: HashMap::new(),
        enums: HashMap::new(),
        variants: HashMap::new(),
        fns: HashMap::new(),
        diags: Vec::new(),
        scopes: Vec::new(),
        tparams: Vec::new(),
        bind_mut: false,
        ctx: Ctx::new("", false, Type::Unit, vec![], 0, false),
    };
    c.collect(prog);
    c.set_variance();
    for item in &prog.items {
        match item {
            Item::Fn(f) => c.check_fn(f),
            Item::Test(t) => c.check_test(t),
            _ => {}
        }
    }
    c.const_cycles(prog);
    let main_effects = c.fns.get("main").map(|s| s.effects.clone());
    c.diags.sort_by_key(|d| d.span.start);
    CheckResult { diags: c.diags, main_effects }
}

fn names(tp: &[(String, Span)]) -> Vec<String> {
    tp.iter().map(|(n, _)| n.clone()).collect()
}

impl Checker {
    fn mention(&mut self, name: &str) {
        if !self.ctx.is_test {
            let list = self.refs.entry(self.ctx.name.clone()).or_default();
            if !list.iter().any(|n| n == name) {
                list.push(name.to_string());
            }
        }
    }

    /// A constant whose value needs the constant itself, directly or
    /// through other constants and functions, could never be computed.
    fn const_cycles(&mut self, prog: &Program) {
        for item in &prog.items {
            let Item::Fn(f) = item else { continue };
            if !f.is_const {
                continue;
            }
            // Depth-first search for a path back to `f`.
            let mut path: Vec<(String, usize)> = vec![(f.name.clone(), 0)];
            let mut seen: Vec<String> = Vec::new();
            let mut found: Option<Vec<String>> = None;
            while let Some((cur, i)) = path.last().cloned() {
                let next = self.refs.get(&cur).and_then(|l| l.get(i)).cloned();
                path.last_mut().unwrap().1 += 1;
                match next {
                    None => {
                        path.pop();
                    }
                    Some(n) if n == f.name => {
                        found = Some(path.iter().map(|(p, _)| p.clone()).collect());
                        break;
                    }
                    Some(n) if seen.contains(&n) => {}
                    Some(n) => {
                        seen.push(n.clone());
                        path.push((n, 0));
                    }
                }
            }
            if let Some(chain) = found {
                let shown: Vec<String> = chain.iter().chain([&f.name]).map(|n| format!("`{}`", crate::diag::clean(n))).collect();
                self.err(Diag::new("E0509", f.name_span, format!("constant `{}` depends on itself", f.name))
                    .label("its value needs its own value")
                    .help(format!("the chain is {}; a constant may use other constants and functions, but not ones that lead back to it", shown.join(" -> "))));
            }
        }
    }

    fn err(&mut self, mut d: Diag) {
        // `expected Tree, found Tree`: one of them is another file's private type.
        if d.code == "E0101" && d.help.is_none() && d.message.contains(crate::diag::PRIVATE_MARK) {
            let names: Vec<&str> = d.message.split('`').skip(1).step_by(2).collect();
            if names.len() == 2 && names[0] != names[1] && crate::diag::clean(names[0]) == crate::diag::clean(names[1]) {
                d = d.help("these are two different types with the same name: one is `private` to the file that declares it");
            }
        }
        self.diags.push(d);
    }

    // ---------- declarations ----------

    fn check_tparams(&mut self, tp: &[(String, Span)]) {
        for (i, (n, sp)) in tp.iter().enumerate() {
            if RESERVED.contains(&plain(n)) || self.structs.contains_key(n) || self.enums.contains_key(n) {
                self.err(Diag::new("E0206", *sp, format!("type parameter `{n}` has the same name as an existing type"))
                    .help("use a short unused name such as `T`, `U`, `K` or `V`"));
            } else if tp[..i].iter().any(|(m, _)| m == n) {
                self.err(Diag::new("E0206", *sp, format!("type parameter `{n}` is listed more than once")));
            }
        }
    }

    /// Work out which type parameters are covariant (see `COVARIANT`): start
    /// by assuming all are, and withdraw until nothing changes.
    fn set_variance(&self) {
        let decls: Vec<(&String, &Vec<String>, Vec<&Type>)> = self
            .structs
            .iter()
            .map(|(n, d)| (n, &d.tparams, d.fields.iter().map(|(_, t)| t).collect()))
            .chain(self.enums.iter().map(|(n, d)| (n, &d.tparams, d.variants.iter().flat_map(|(_, ts)| ts.iter()).collect())))
            .collect();
        let mut cov: HashMap<String, Vec<bool>> = decls.iter().map(|(n, tp, _)| ((*n).clone(), vec![true; tp.len()])).collect();
        loop {
            let mut changed = false;
            for (name, tparams, types) in &decls {
                for (i, p) in tparams.iter().enumerate() {
                    if cov[*name][i] && types.iter().any(|t| occurs_unsafe(t, p, true, &cov)) {
                        cov.get_mut(*name).unwrap()[i] = false;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        COVARIANT.with(|c| *c.borrow_mut() = cov);
    }

    fn collect(&mut self, prog: &Program) {
        for item in &prog.items {
            let (name, span, is_struct) = match item {
                Item::Struct(s) => (&s.name, s.span, true),
                Item::Enum(e) => (&e.name, e.span, false),
                _ => continue,
            };
            if RESERVED.contains(&plain(name)) {
                self.err(Diag::new("E0206", span, format!("`{name}` is a built-in name and cannot be redefined")));
            } else if self.structs.contains_key(name) || self.enums.contains_key(name) {
                self.err(Diag::new("E0206", span, format!("type `{name}` is defined more than once")));
            } else if let Item::Struct(s) = item {
                debug_assert!(is_struct);
                self.structs.insert(name.clone(), StructDef { tparams: names(&s.tparams), fields: vec![] });
            } else if let Item::Enum(e) = item {
                self.enums.insert(name.clone(), EnumDef { tparams: names(&e.tparams), variants: vec![] });
            }
        }
        for item in &prog.items {
            match item {
                Item::Struct(s) => {
                    self.check_tparams(&s.tparams);
                    self.tparams = names(&s.tparams);
                    let mut fields: Vec<(String, Type)> = Vec::new();
                    for (n, sp, te) in &s.fields {
                        if fields.iter().any(|(f, _)| f == n) {
                            self.err(Diag::new("E0206", *sp, format!("field `{n}` is defined more than once")));
                        }
                        let t = self.resolve(te);
                        fields.push((n.clone(), t));
                    }
                    if let Some(def) = self.structs.get_mut(&s.name) {
                        def.fields = fields;
                    }
                }
                Item::Enum(e) => {
                    self.check_tparams(&e.tparams);
                    self.tparams = names(&e.tparams);
                    let mut vs = Vec::new();
                    for (i, v) in e.variants.iter().enumerate() {
                        if RESERVED.contains(&plain(&v.name))
                            || self.variants.contains_key(&v.name)
                            || self.structs.contains_key(&v.name)
                            || self.enums.contains_key(&v.name)
                        {
                            self.err(Diag::new(
                                "E0206",
                                v.span,
                                format!("the name `{}` is already used by another type or variant", v.name),
                            )
                            .help("variant names are global; pick a unique name"));
                        } else {
                            self.variants.insert(v.name.clone(), (e.name.clone(), i));
                        }
                        let tys = v.fields.iter().map(|t| self.resolve(t)).collect();
                        vs.push((v.name.clone(), tys));
                    }
                    if let Some(def) = self.enums.get_mut(&e.name) {
                        def.variants = vs;
                    }
                }
                _ => {}
            }
        }
        for item in &prog.items {
            if let Item::Fn(f) = item {
                if self.fns.contains_key(&f.name) {
                    self.err(Diag::new(
                        "E0206",
                        f.name_span,
                        format!("{} `{}` is defined more than once", if f.is_const { "constant" } else { "function" }, f.name),
                    )
                    .help("functions and constants share one set of names"));
                    continue;
                }
                self.check_tparams(&f.tparams);
                self.tparams = names(&f.tparams);
                self.evars_ok = true;
                let mut params: Vec<(String, Type)> = Vec::new();
                for p in &f.params {
                    if params.iter().any(|(n, _)| n == &p.name) {
                        self.err(Diag::new("E0206", p.span, format!("parameter `{}` is defined more than once", p.name)));
                    }
                    let t = self.resolve(&p.ty);
                    params.push((p.name.clone(), t));
                }
                let ret = f.ret.as_ref().map(|t| self.resolve(t)).unwrap_or(Type::Unit);
                let effects = self.effects(&f.effects);
                self.evars_ok = false;
                // A function's own `! e` must come from a function it is given.
                for (e, sp) in &f.effects {
                    let given = params.iter().any(|(_, t)| any_ty(t, &|x| matches!(x, Type::Fn(_, _, effs) if effs.contains(e))));
                    if is_evar(e) && !given {
                        self.err(Diag::new("E0302", *sp, format!("effect variable `{e}` is not the effect of any parameter"))
                            .help(format!("`! {e}` means \"whatever effects the function passed in has\": give a parameter the type `Fn(...) -> ... ! {e}`, or name a real effect ({})", EFFECTS.join(", "))));
                    }
                }
                if f.name == "main" {
                    let ok_ret = matches!(&ret, Type::Unit | Type::Hole)
                        || matches!(&ret, Type::Res(t, _) if **t == Type::Unit);
                    if !f.params.is_empty() || !f.tparams.is_empty() || !ok_ret {
                        self.err(Diag::new(
                            "E0505",
                            f.name_span,
                            "`main` must take no parameters and return `Unit` or `Result[Unit, E]`",
                        )
                        .help("read command-line arguments with `args()` (effect `env`)"));
                    }
                }
                self.fns.insert(f.name.clone(), FnSig { tparams: names(&f.tparams), params, ret, effects, is_const: f.is_const });
            }
        }
        self.tparams.clear();
        let mut test_names: Vec<&str> = Vec::new();
        for item in &prog.items {
            if let Item::Test(t) = item {
                if test_names.contains(&t.name.as_str()) {
                    self.err(Diag::new("E0206", t.span, format!("test \"{}\" is defined more than once", t.name))
                        .help("give every test a unique name so its result can be told apart"));
                }
                test_names.push(&t.name);
            }
        }
    }

    fn effects(&mut self, effs: &[(String, Span)]) -> Vec<String> {
        let mut out = Vec::new();
        for (e, sp) in effs {
            if EFFECTS.contains(&e.as_str()) || (is_evar(e) && self.evars_ok) {
                if !out.contains(e) {
                    out.push(e.clone());
                }
            } else if is_evar(e) {
                self.err(Diag::new("E0302", *sp, format!("effect variable `{e}` cannot be used here"))
                    .help("an effect variable belongs to a function signature: `fn each[T](xs: List[T], f: Fn(T) -> Unit ! e) ! e`"));
            } else {
                let mut d = Diag::new("E0302", *sp, format!("unknown effect `{e}`"))
                    .help(format!("valid effects: {}", EFFECTS.join(", ")));
                if let Some(s) = suggest(e, EFFECTS.iter().copied()) {
                    d = d.guess(*sp, s);
                }
                self.err(d);
            }
        }
        out
    }

    fn resolve(&mut self, te: &TypeExpr) -> Type {
        let args: Vec<Type> = te.args.iter().map(|a| self.resolve(a)).collect();
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Type::Hole);
        let (ty, arity) = match te.name.as_str() {
            n if self.tparams.iter().any(|p| p == n) => (Type::Var(n.to_string()), 0),
            "Int" => (Type::Int, 0),
            "Float" => (Type::Float, 0),
            "Bool" => (Type::Bool, 0),
            "Str" => (Type::Str, 0),
            "Unit" => (Type::Unit, 0),
            "List" => (list(arg(0)), 1),
            "Option" => (opt(arg(0)), 1),
            "Result" => (res(arg(0), arg(1)), 2),
            "Map" => {
                if args.len() == 2 && !matches!(args[0], Type::Int | Type::Str | Type::Bool | Type::Hole) {
                    self.err(Diag::new(
                        "E0202",
                        te.args[0].span,
                        format!("`Map` keys must be `Int`, `Str` or `Bool`, found `{}`", args[0]),
                    )
                    .help("derive a Str or Int key from the value, or keep a List and use `find`"));
                }
                (map_of(arg(0), arg(1)), 2)
            }
            "(tuple)" => return Type::Tuple(args),
            "Fn" => {
                let effects = self.effects(&te.effects);
                let mut ps = args.clone();
                let ret = ps.pop().unwrap_or(Type::Unit);
                return Type::Fn(ps, Box::new(ret), effects);
            }
            n if self.structs.contains_key(n) => {
                (Type::Struct(n.to_string(), args.clone()), self.structs[n].tparams.len())
            }
            n if self.enums.contains_key(n) => (Type::Enum(n.to_string(), args.clone()), self.enums[n].tparams.len()),
            n => {
                let mut d = Diag::new("E0202", te.span, format!("unknown type `{n}`"));
                if self.structs.keys().chain(self.enums.keys()).any(|k| k.contains(crate::diag::PRIVATE_MARK) && plain(k) == n) {
                    self.err(d.help(format!("a type `{n}` exists in another file, but it is `private` there")));
                    return Type::Hole;
                }
                let known = RESERVED[..BUILTIN_TYPES]
                    .iter()
                    .copied()
                    .chain(self.structs.keys().map(|s| s.as_str()))
                    .chain(self.enums.keys().map(|s| s.as_str()))
                    .filter(|k| !k.contains(crate::diag::PRIVATE_MARK));
                if let Some(alias) = type_alias_hint(n) {
                    d = d.help(format!("the Worm type is `{alias}`")).fix(Span::new(te.span.start, te.span.start + n.len()), alias);
                } else if let Some(s) = suggest(n, known) {
                    d = d.help(format!("did you mean `{s}`?")).guess(Span::new(te.span.start, te.span.start + n.len()), s);
                } else if n.len() == 1 {
                    d = d.help(format!("to use a type parameter, declare it after the name: `fn name[{n}](...)`"));
                } else {
                    d = d.help("built-in types: Int, Float, Bool, Str, Unit, List[T], Option[T], Result[T, E], Map[K, V], Fn(A) -> R");
                }
                self.err(d);
                return Type::Hole;
            }
        };
        if args.len() != arity {
            let example = match arity {
                0 => te.name.clone(),
                1 => format!("{}[Int]", te.name),
                _ => format!("{}[{}]", te.name, vec!["Str"; arity].join(", ")),
            };
            self.err(Diag::new(
                "E0202",
                te.span,
                format!("type `{}` takes {arity} type argument(s), found {}", te.name, args.len()),
            )
            .help(format!("for example `{example}`")));
            // Keep going with holes in the missing positions.
            return match ty {
                Type::Struct(n, _) => Type::Struct(n, vec![Type::Hole; arity]),
                Type::Enum(n, _) => Type::Enum(n, vec![Type::Hole; arity]),
                other => other,
            };
        }
        ty
    }

    // ---------- scopes ----------

    fn declare(&mut self, name: &str, ty: Type, mutable: bool) {
        if name != "_" {
            let var = Var { ty, mutable, kw: None, decl: None, used: std::cell::Cell::new(false) };
            if let Some(old) = self.scopes.last_mut().unwrap().insert(name.to_string(), var) {
                self.report_unused(name, &old);
            }
        }
    }

    fn report_unused(&mut self, name: &str, v: &Var) {
        // Only in code that is otherwise clean: after another error the
        // variable may be unused just because checking stopped early.
        if self.diags.len() > self.fn_diags {
            return;
        }
        if let (Some(sp), false, false) = (v.decl, v.used.get(), name.starts_with('_')) {
            self.err(Diag::new("E0508", sp, format!("variable `{name}` is never read"))
                .label("declared here")
                .help(format!("remove it, or if only the side effect matters write `let _ = ...` (or name it `_{name}`)")));
        }
    }

    fn pop_scope(&mut self) {
        if let Some(scope) = self.scopes.pop() {
            let mut unused: Vec<(&String, &Var)> = scope.iter().collect();
            unused.sort_by_key(|(_, v)| v.decl.map(|s| s.start));
            let unused: Vec<(String, Option<Span>, bool)> =
                unused.into_iter().map(|(n, v)| (n.clone(), v.decl, v.used.get())).collect();
            for (n, decl, used) in unused {
                let v = Var { ty: Type::Unit, mutable: false, kw: None, decl, used: std::cell::Cell::new(used) };
                self.report_unused(&n, &v);
            }
        }
    }

    /// (type, mutable, captured by the current lambda)
    fn lookup(&self, name: &str) -> Option<(Type, bool, bool)> {
        for (i, s) in self.scopes.iter().enumerate().rev() {
            if let Some(v) = s.get(name) {
                v.used.set(true);
                let captured = self.ctx.lambda_base.map_or(false, |b| i < b);
                return Some((v.ty.clone(), v.mutable, captured));
            }
        }
        None
    }

    // ---------- functions ----------

    fn check_fn(&mut self, f: &FnDecl) {
        if f.broken {
            return; // its body did not parse; the syntax error is already reported
        }
        let Some(sig) = self.fns.get(&f.name).cloned() else { return };
        if sig.params.len() != f.params.len() || sig.params.iter().zip(&f.params).any(|((n, _), p)| *n != p.name) {
            return; // duplicate definition, already reported
        }
        self.tparams = sig.tparams.clone();
        self.ctx = Ctx::new(&f.name, false, sig.ret.clone(), sig.effects.clone(), f.sig_end, !f.effects.is_empty());
        self.ret_fn = f.ret_fn;
        self.in_const = f.is_const;
        self.fn_diags = self.diags.len();
        self.evars_ok = true;
        self.scopes = vec![HashMap::new()];
        for (n, t) in &sig.params {
            self.declare(n, t.clone(), false);
        }
        self.ctx.contract = Some("requires");
        for r in &f.requires {
            let t = self.expr(r);
            self.expect(&Type::Bool, &t, r.span);
        }
        self.ctx.contract = Some("ensures");
        if !f.ensures.is_empty() {
            if let Some(p) = f.params.iter().find(|p| p.name == "result") {
                self.err(Diag::new("E0206", p.span, "a parameter cannot be called `result` in a function with `ensures`")
                    .help("inside `ensures`, `result` means the returned value; rename the parameter"));
            }
        }
        self.scopes.push(HashMap::new());
        self.declare("result", sig.ret.clone(), false);
        for r in &f.ensures {
            let t = self.expr(r);
            self.expect(&Type::Bool, &t, r.span);
        }
        self.pop_scope();
        self.ctx.contract = None;

        let used = sig.ret != Type::Unit;
        let t = self.block_with(&f.body, used, Some(&sig.ret));
        if used && !compatible(&sig.ret, &t) {
            let span = match f.body.stmts.last() {
                Some(Stmt::Expr(e)) => e.span,
                _ => Span::new(f.body.span.end.saturating_sub(1), f.body.span.end),
            };
            let mut d = Diag::new(
                "E0101",
                span,
                if f.is_const {
                    format!("constant `{}` is declared as `{}`, but its value is `{t}`", f.name, sig.ret)
                } else {
                    format!("function `{}` returns `{}`, but its body evaluates to `{t}`", f.name, sig.ret)
                },
            )
            .label(format!("expected `{}`", sig.ret));
            d = match Self::mismatch_hint(&sig.ret, &t) {
                Some(h) => d.help(h),
                None if t == Type::Unit && !f.is_const => d.help(format!(
                    "make the last line of the body an expression of type `{}`, or use `return`",
                    sig.ret
                )),
                None => d,
            };
            self.err(d);
        }
        self.tparams.clear();
        self.in_const = false;
    }

    fn check_test(&mut self, t: &TestDecl) {
        let effects = self.effects(&t.effects);
        self.ctx = Ctx::new(&t.name, true, Type::Unit, effects, t.sig_end, !t.effects.is_empty());
        self.ret_fn = None;
        self.fn_diags = self.diags.len();
        self.evars_ok = false;
        if let Some((code, sp)) = &t.fails {
            let known = code.len() == 5
                && code.starts_with("R00")
                && code[1..].parse::<u32>().is_ok_and(|n| (1..=13).contains(&n) && n != 11); // R0014 ends the whole run
            if !known {
                self.err(Diag::new("E0205", *sp, format!("`{code}` is not a runtime error code"))
                    .help("use a code from the runtime error table of `worm spec`, e.g. R0004 (precondition violated) or R0006 (assertion failed)"));
            }
        }
        self.scopes = vec![HashMap::new()];
        self.block(&t.body, false);
    }

    fn mismatch_hint(expected: &Type, actual: &Type) -> Option<String> {
        let has_fn = |t: &Type| any_ty(t, &|x| matches!(x, Type::Fn(..)));
        Some(match (expected, actual) {
            _ if has_fn(actual) && !has_fn(expected) => {
                "a function or a variant that carries data is used here without its arguments; call it: `name(...)`".into()
            }
            (Type::Struct(n1, a1), Type::Struct(n2, a2)) | (Type::Enum(n1, a1), Type::Enum(n2, a2)) if n1 == n2 && targs_agree(n1, a1, a2) && !same_effects(expected, actual) => {
                format!("an earlier argument fixed the type as `{}`; pass the value with more effects first, or annotate the one with fewer: `let x: {} = ...`", crate::diag::clean(&expected.to_string()), crate::diag::clean(&actual.to_string()))
            }
            (Type::Struct(n1, _), Type::Struct(n2, _)) | (Type::Enum(n1, _), Type::Enum(n2, _)) if n1 == n2 && !same_effects(expected, actual) => {
                format!("the type arguments of `{}` must declare exactly the same effects; annotate the value where it is built, e.g. `let x: {} = ...`", crate::diag::clean(n1), crate::diag::clean(&expected.to_string()))
            }
            (Type::Fn(_, _, want), Type::Fn(_, _, got)) if !want.is_empty() && join(expected, actual).is_some() && got.iter().any(|e| !want.contains(e)) => {
                let extra: Vec<String> = got.iter().filter(|e| !want.contains(e)).map(|e| format!("`{e}`")).collect();
                format!("the expected function type allows only `{}`, but this function also needs {}", want.join(", "), extra.join(", "))
            }
            (Type::Float, Type::Int) => "convert with `to_float(...)`; Worm never converts numbers implicitly".into(),
            (Type::Int, Type::Float) => "convert with `to_int(...)`; Worm never converts numbers implicitly".into(),
            (Type::Fn(..), Type::Fn(..)) if join(expected, actual).is_some() => {
                "a function with effects cannot be used where a pure one is expected; do effectful work in a `for` loop, or declare the parameter as `Fn(...) -> ... ! effect`".into()
            }
            (Type::Str, a) if !matches!(a, Type::Unit | Type::Fn(..)) => {
                "convert with `str(...)` or interpolate: `\"{value}\"`".into()
            }
            (e, Type::Opt(a)) if join(e, a).is_some() => {
                "this is an Option: handle `None` with `match`, `unwrap_or(value, default)` or `?`".into()
            }
            (e, Type::Res(a, _)) if join(e, a).is_some() => {
                "this is a Result: propagate the error with `?` or handle it with `match`".into()
            }
            (Type::Opt(e), Type::Res(a, _)) if join(e, a).is_some() => {
                "this is a Result, not an Option: convert it with `ok(...)`, which drops the error".into()
            }
            (Type::Res(e, _), Type::Opt(a)) if join(e, a).is_some() => {
                "this is an Option, not a Result: convert it with `ok_or(value, error)`".into()
            }
            (Type::Opt(e), a) if join(e, a).is_some() => "wrap the value: `Some(...)`".into(),
            (Type::Res(e, _), a) if join(e, a).is_some() => "wrap the value: `Ok(...)`".into(),
            (e, Type::Fn(ps, r, _)) if ps.is_empty() && join(e, r).is_some() => {
                "this is a function value; call it with `()` to get its result".into()
            }
            _ => return None,
        })
    }

    fn expect(&mut self, expected: &Type, actual: &Type, span: Span) {
        if !compatible(expected, actual) {
            let mut d = Diag::new("E0101", span, format!("expected `{expected}`, found `{actual}`"))
                .label(format!("this is `{actual}`"));
            if let Some(h) = Self::mismatch_hint(expected, actual) {
                d = d.help(h);
            }
            self.err(d);
        }
    }

    // ---------- statements ----------

    fn block(&mut self, b: &Block, value_used: bool) -> Type {
        self.block_with(b, value_used, None)
    }

    fn block_with(&mut self, b: &Block, value_used: bool, expected: Option<&Type>) -> Type {
        self.scopes.push(HashMap::new());
        let mut last = Type::Unit;
        let n = b.stmts.len();
        for (i, s) in b.stmts.iter().enumerate() {
            last = match s {
                Stmt::Expr(e) if i + 1 == n => self.expr_with(e, expected),
                _ => self.stmt(s),
            };
            if let Stmt::Expr(e) = s {
                let discarded = i + 1 < n || !value_used;
                if discarded && matches!(last, Type::Res(..)) {
                    self.err(Diag::new("E0501", e.span, "this `Result` is never used, so an error would be silently ignored")
                        .label(format!("this is `{last}`"))
                        .help("propagate it with `?`, handle it with `match`, or discard it explicitly: `let _ = ...`"));
                } else if discarded && !matches!(last, Type::Unit | Type::Hole) {
                    self.unused_value(e, &last);
                }
            }
        }
        self.pop_scope();
        last
    }

    fn unused_value(&mut self, e: &Expr, ty: &Type) {
        let mut d = Diag::new("E0507", e.span, format!("this `{ty}` value is computed and then thrown away"))
            .label("never used");
        let copy_of = match &e.kind {
            ExprKind::Call { name, args, .. } if RETURNS_COPY.contains(&name.as_str()) && !self.fns.contains_key(name) => {
                match args.first().map(|a| &a.value.kind) {
                    Some(ExprKind::Var(x)) => Some((name.clone(), x.clone())),
                    _ => None,
                }
            }
            _ => None,
        };
        d = match copy_of {
            Some((f, x)) => {
                let d = d.help(format!(
                    "`{f}` returns a new value and leaves `{x}` unchanged; assign it back: `{x} = {f}({x}, ...)`"
                ));
                match self.lookup(&x) {
                    Some((_, true, false)) => d.fix(Span::new(e.span.start, e.span.start), format!("{x} = ")),
                    _ => d,
                }
            }
            None => d.help("use it, bind it with `let name = ...`, or discard it explicitly with `let _ = ...`"),
        };
        self.err(d);
    }

    fn root_var(e: &Expr) -> Option<(&str, Span)> {
        match &e.kind {
            ExprKind::Var(n) => Some((n, e.span)),
            ExprKind::Field(b, _, _) | ExprKind::Index(b, _) => Self::root_var(b),
            _ => None,
        }
    }

    fn stmt(&mut self, s: &Stmt) -> Type {
        match s {
            Stmt::LetPat { pat, mutable, value } => {
                let before = self.diags.len();
                let vt = self.expr(value);
                if !Self::irrefutable(pat) {
                    self.err(Diag::new("E0402", pat.span, "a `let` pattern must always match")
                        .help("only names, `_` and tuples of those are allowed here; use `match` for anything that can fail"));
                }
                if has_hole(&vt) && !matches!(vt, Type::Hole) && self.diags.len() == before {
                    self.err(Diag::new("E0103", pat.span, "cannot infer the full type of this pattern")
                        .label(format!("inferred `{vt}`"))
                        .help("give the value a type first, e.g. `let pair: (Int, Str) = ...`"));
                }
                self.bind_mut = *mutable;
                self.pattern(pat, &vt);
                self.bind_mut = false;
                Type::Unit
            }
            Stmt::Let { name, name_span, kw_span, mutable, ty, value } => {
                if let ExprKind::If(_, _, None) = &value.kind {
                    let before = self.diags.len();
                    self.expr(value);
                    self.diags.truncate(before);
                    self.err(Diag::new("E0101", value.span, "an `if` without `else` has no value")
                        .help("add an `else { ... }` branch that produces the value for the other case"));
                    self.declare(name, Type::Hole, *mutable);
                    return Type::Unit;
                }
                let t = match ty {
                    Some(te) => {
                        let dt = self.resolve(te);
                        let vt = self.expr_with(value, Some(&dt));
                        self.expect(&dt, &vt, value.span);
                        dt
                    }
                    None => {
                        let before = self.diags.len();
                        let vt = self.expr(value);
                        if has_hole(&vt) && !matches!(vt, Type::Hole) && self.diags.len() == before {
                            let kw = if *mutable { "var" } else { "let" };
                            let example = format!("{vt}").replace('_', "Int");
                            self.err(Diag::new("E0103", *name_span, format!("cannot infer the full type of `{name}`"))
                                .label(format!("inferred `{vt}`"))
                                .help(format!("add a type annotation, e.g. `{kw} {name}: {example} = ...`")));
                        }
                        vt
                    }
                };
                self.declare(name, t, *mutable);
                if let Some(v) = self.scopes.last_mut().and_then(|s| s.get_mut(name)) {
                    v.decl = Some(*name_span);
                    v.kw = Some(*kw_span);
                }
                Type::Unit
            }
            Stmt::Assign { target, value, op } => {
                // Writing to a variable is not a use of it.
                let root = Self::root_var(target).map(|(n, _)| n.to_string());
                let find = |c: &Self, n: &str| c.scopes.iter().rev().find_map(|s| s.get(n)).map(|v| v.used.get());
                let was_used = root.as_deref().and_then(|n| find(self, n));
                let tt = self.expr(target);
                // ...unless one of the target's own index expressions reads it.
                fn index_reads(e: &Expr, root: &str) -> bool {
                    match &e.kind {
                        ExprKind::Field(b, _, _) => index_reads(b, root),
                        ExprKind::Index(b, i) => count_var(i, root) > 0 || index_reads(b, root),
                        _ => false,
                    }
                }
                if let (Some(n), Some(false)) = (root.as_deref(), was_used) {
                    if !index_reads(target, n) {
                        if let Some(v) = self.scopes.iter().rev().find_map(|s| s.get(n)) {
                            v.used.set(false);
                        }
                    }
                }
                match op {
                    None => {
                        let vt = self.expr_with(value, Some(&tt));
                        self.expect(&tt, &vt, value.span);
                    }
                    Some(op) => {
                        let vt = self.expr(value);
                        let rt = self.binary(*op, &tt, &vt, target.span.to(value.span));
                        self.expect(&tt, &rt, value.span);
                    }
                }
                if Self::root_var(target).is_none() {
                    self.err(Diag::new("E0207", target.span, "cannot assign into a temporary value")
                        .label("this is not stored in a variable")
                        .help("bind the value with `var name = ...` first, then assign to `name.field` or `name[i]`"));
                }
                if let Some((root, span)) = Self::root_var(target) {
                    let used_so_far = find(self, root);
                    let found = self.lookup(root);
                    if let (Some(false), Some(v)) = (used_so_far, self.scopes.iter().rev().find_map(|s| s.get(root))) {
                        v.used.set(false);
                    }
                    match found {
                        None if self.fns.get(root).is_some_and(|s| s.is_const) => self.err(Diag::new(
                            "E0207",
                            span,
                            format!("cannot assign to `{root}`: it is a constant"),
                        )
                        .help(format!("a constant never changes; copy it into a variable first: `var x = {root}`"))),
                        None if self.fns.contains_key(root) || BUILTINS.contains(&root) => self.err(Diag::new(
                            "E0207",
                            span,
                            format!("cannot assign to `{root}`: it is a function, not a variable"),
                        )),
                        Some((_, _, true)) => self.err(Diag::new(
                            "E0207",
                            span,
                            format!("cannot assign to `{root}` inside a lambda: closures capture variables by value"),
                        )
                        .help("return the new value from the lambda and assign it outside")),
                        Some((_, false, _)) => {
                            let mut d = Diag::new("E0207", span, format!("cannot assign to `{root}`: it is immutable"))
                                .help(format!(
                                    "declare it with `var {root} = ...` to make it mutable (parameters are always immutable; copy them into a `var`)"
                                ));
                            let kw = self.scopes.iter().rev().find_map(|s| s.get(root)).and_then(|v| v.kw);
                            if let Some(kw) = kw {
                                d = d.fix(kw, "var");
                            }
                            self.err(d)
                        }
                        _ => {}
                    }
                }
                Type::Unit
            }
            Stmt::Expr(e) => self.expr(e),
            Stmt::Return(v, span) => {
                let want = if self.ctx.lambda_base.is_none() { Some(self.ctx.ret.clone()) } else { None };
                let t = match v {
                    Some(e) => self.expr_with(e, want.as_ref()),
                    None => Type::Unit,
                };
                if self.ctx.lambda_base.is_some() {
                    self.err(Diag::new("E0504", *span, "`return` cannot be used inside a lambda")
                        .help("a lambda evaluates to the value of its last expression; use `if`/`match` to choose it"));
                } else if let Some(kind) = self.ctx.contract {
                    self.err(Diag::new("E0304", *span, format!("`return` cannot be used in a `{kind}` clause"))
                        .help("a contract is a plain Bool condition"));
                } else {
                    let ret = self.ctx.ret.clone();
                    self.expect(&ret, &t, v.as_ref().map_or(*span, |e| e.span));
                }
                Type::Hole
            }
            Stmt::Break(span) | Stmt::Continue(span) => {
                if self.ctx.loop_depth == 0 {
                    self.err(Diag::new("E0503", *span, "`break` and `continue` can only be used inside a loop"));
                }
                Type::Hole
            }
            Stmt::While { cond, body } => {
                let ct = self.expr(cond);
                self.expect(&Type::Bool, &ct, cond.span);
                self.ctx.loop_depth += 1;
                self.block(body, false);
                self.ctx.loop_depth -= 1;
                // `while true` without `break` never falls through.
                if matches!(cond.kind, ExprKind::Bool(true)) && !has_break(body) {
                    Type::Hole
                } else {
                    Type::Unit
                }
            }
            Stmt::For { pat, iter, body } => {
                let it = self.expr(iter);
                let elem = match it {
                    Type::List(t) => *t,
                    Type::Hole => Type::Hole,
                    other => {
                        let help = match other {
                            Type::Int => "to count, iterate over `range(0, n)`",
                            Type::Str => "to iterate over characters use `chars(s)`",
                            Type::Map(..) => "iterate over `entries(m)` (`for (k, v) in entries(m)`), `keys(m)` or `values(m)`",
                            _ => "`for` iterates over a `List[T]`",
                        };
                        self.err(Diag::new("E0101", iter.span, format!("`for` needs a `List`, found `{other}`")).help(help));
                        Type::Hole
                    }
                };
                self.scopes.push(HashMap::new());
                if !Self::irrefutable(pat) {
                    self.err(Diag::new("E0402", pat.span, "a loop pattern must always match")
                        .help("write `for x in list` or `for (a, b) in list_of_pairs`"));
                }
                self.pattern(pat, &elem);
                self.ctx.loop_depth += 1;
                self.block(body, false);
                self.ctx.loop_depth -= 1;
                self.pop_scope();
                Type::Unit
            }
            Stmt::Assert(cond, _) => {
                let t = self.expr(cond);
                self.expect(&Type::Bool, &t, cond.span);
                Type::Unit
            }
        }
    }

    // ---------- expressions ----------

    /// Check an expression that has a known target type (only lambdas use it,
    /// to infer their parameter types).
    fn expr(&mut self, e: &Expr) -> Type {
        self.expr_with(e, None)
    }

    fn lambda(&mut self, e: &Expr, expected: Option<&Type>) -> Type {
        let ExprKind::Lambda { params, body, .. } = &e.kind else { unreachable!() };
        let exp_params: Option<&Vec<Type>> = match expected {
            Some(Type::Fn(ps, _, _)) => {
                if ps.len() != params.len() {
                    self.err(Diag::new(
                        "E0204",
                        e.span,
                        format!("this lambda takes {} parameter(s), but {} are expected here", params.len(), ps.len()),
                    ));
                    None
                } else {
                    Some(ps)
                }
            }
            _ => None,
        };
        let mut ptys = Vec::new();
        for (i, p) in params.iter().enumerate() {
            if p.name != "_" && params[..i].iter().any(|q| q.name == p.name) {
                self.err(Diag::new("E0206", p.span, format!("parameter `{}` is defined more than once", p.name)));
            }
            let t = match &p.ty {
                Some(te) => self.resolve(te),
                None => match exp_params.map(|ps| &ps[i]) {
                    Some(t) if !has_hole(t) => t.clone(),
                    _ => {
                        self.err(Diag::new("E0103", p.span, format!("cannot infer the type of lambda parameter `{}`", p.name))
                            .help(format!("write its type: `fn({}: Type) => ...`; nothing around the lambda fixes it (an empty `[]` or `None` beside it has no element type either)", p.name)));
                        Type::Hole
                    }
                },
            };
            ptys.push(t);
        }
        let saved_loop = std::mem::replace(&mut self.ctx.loop_depth, 0);
        let saved_base = self.ctx.lambda_base.replace(self.scopes.len());
        let saved_used = std::mem::take(&mut self.ctx.lambda_used);
        self.scopes.push(HashMap::new());
        for (p, t) in params.iter().zip(&ptys) {
            self.declare(&p.name, t.clone(), false);
        }
        let want_ret = match expected {
            Some(Type::Fn(_, r, _)) if !has_hole(r) => Some((**r).clone()),
            _ => None,
        };
        let rt = self.expr_with(body, want_ret.as_ref());
        self.pop_scope();
        let used = std::mem::replace(&mut self.ctx.lambda_used, saved_used);
        self.ctx.lambda_base = saved_base;
        self.ctx.loop_depth = saved_loop;
        // Creating this lambda performed nothing: an enclosing lambda gets
        // these effects only if it calls it.
        Type::Fn(ptys, Box::new(rt), used)
    }

    /// `expected` is the type the context wants, when known. It flows into
    /// the tails of blocks, `if` and `match`, and lets lambdas infer their
    /// parameter types; mismatches are reported by the caller.
    fn expr_with(&mut self, e: &Expr, expected: Option<&Type>) -> Type {
        match &e.kind {
            ExprKind::Int(_) => Type::Int,
            ExprKind::Float(_) => Type::Float,
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::Str(segs) => {
                for s in segs {
                    if let StrSeg::Expr(x) = s {
                        let t = self.expr(x);
                        if matches!(t, Type::Fn(..)) {
                            self.err(Diag::new("E0101", x.span, "a function cannot be interpolated into a string")
                                .help("call it first: `\"{f(x)}\"`"));
                        }
                    }
                }
                Type::Str
            }
            ExprKind::Var(name) => self.var(name, e.span),
            ExprKind::Lambda { .. } => self.lambda(e, expected),
            ExprKind::Ctor(name) => self.ctor(name, e.span),
            ExprKind::CtorCall { name, args, .. }
                if args.len() == 1
                    && args[0].name.is_none()
                    && matches!(
                        (name.as_str(), expected),
                        ("Some", Some(Type::Opt(_))) | ("Ok" | "Err", Some(Type::Res(..)))
                    ) =>
            {
                // `Some(fn(x) => ...)` where an `Option[Fn(..) -> ..]` is expected:
                // the expected type flows into the argument.
                let inner = &args[0].value;
                match (name.as_str(), expected) {
                    ("Some", Some(Type::Opt(t))) => opt(self.expr_with(inner, Some(t))),
                    ("Ok", Some(Type::Res(t, _))) => res(self.expr_with(inner, Some(t)), Type::Hole),
                    ("Err", Some(Type::Res(_, t))) => res(Type::Hole, self.expr_with(inner, Some(t))),
                    _ => unreachable!(),
                }
            }
            ExprKind::CtorCall { name, name_span, args, base } => {
                self.ctor_call(name, *name_span, args, base.as_deref(), e.span, expected)
            }
            ExprKind::Call { name, name_span, args, method } => self.call(name, *name_span, args, *method, e.span),
            ExprKind::Take(inner) => self.expr_with(inner, expected),
            ExprKind::CallValue(f, args) => match self.expr(f) {
                Type::Fn(ps, r, effs) => {
                    let (t, _) = self.apply("this function value", &ps, &r, 0, args, e.span);
                    self.use_effects("this function value", &effs, f.span);
                    t
                }
                Type::Hole => {
                    self.positional("this call", args);
                    Type::Hole
                }
                other => {
                    self.positional("this call", args);
                    self.err(Diag::new("E0101", f.span, format!("cannot call a value of type `{other}`"))
                        .label("not a function"));
                    Type::Hole
                }
            },
            ExprKind::Field(base, name, name_span) => {
                let bt = self.expr(base);
                match &bt {
                    Type::Struct(sn, targs) => {
                        let def = self.structs.get(sn).cloned().unwrap_or_default();
                        match def.fields.iter().find(|(f, _)| f == name) {
                            Some((_, t)) => subst_vars(t, &def.tparams, targs),
                            None => {
                                let mut d = Diag::new("E0205", *name_span, format!("struct `{sn}` has no field `{name}`"));
                                let names: Vec<&str> = def.fields.iter().map(|(f, _)| f.as_str()).collect();
                                d = match suggest(name, names.iter().copied()) {
                                    Some(s) => d.help(format!("did you mean `{s}`?")).guess(*name_span, s),
                                    None => d.help(format!("fields of `{sn}`: {}", names.join(", "))),
                                };
                                self.err(d);
                                Type::Hole
                            }
                        }
                    }
                    Type::Hole => Type::Hole,
                    other => {
                        let mut d = Diag::new("E0205", *name_span, format!("type `{other}` has no fields"));
                        if name == "len" || name == "length" || name == "size" {
                            d = d.help("use `len(value)` or `value.len()`");
                        }
                        self.err(d);
                        Type::Hole
                    }
                }
            }
            ExprKind::Index(base, idx) => {
                let bt = self.expr(base);
                let it = self.expr(idx);
                match bt {
                    Type::List(t) => {
                        self.expect(&Type::Int, &it, idx.span);
                        *t
                    }
                    Type::Map(k, v) => {
                        self.expect(&k, &it, idx.span);
                        *v
                    }
                    Type::Hole => Type::Hole,
                    other => {
                        let mut d = Diag::new("E0101", base.span, format!("cannot index into `{other}`"));
                        if other == Type::Str {
                            d = d.help("use `substr(s, from, to)`, or convert to characters: `chars(s)[i]`");
                        }
                        self.err(d);
                        Type::Hole
                    }
                }
            }
            ExprKind::Unary(op, inner) => {
                let t = self.expr(inner);
                match op {
                    UnOp::Not => {
                        self.expect(&Type::Bool, &t, inner.span);
                        Type::Bool
                    }
                    UnOp::Neg => match t {
                        Type::Int | Type::Float | Type::Hole => t,
                        other => {
                            self.err(Diag::new("E0104", e.span, format!("cannot negate `{other}`")));
                            Type::Hole
                        }
                    },
                }
            }
            ExprKind::Binary(op, l, r) => {
                let lt = self.expr(l);
                let rt = self.expr(r);
                self.binary(*op, &lt, &rt, e.span)
            }
            ExprKind::If(cond, then, els) => {
                let ct = self.expr(cond);
                self.expect(&Type::Bool, &ct, cond.span);
                let tt = self.block_with(then, els.is_some(), if els.is_some() { expected } else { None });
                match els {
                    None => Type::Unit,
                    Some(el) => {
                        let et = self.expr_with(el, expected);
                        match join(&tt, &et) {
                            Some(j) => j,
                            None => {
                                self.err(Diag::new(
                                    "E0102",
                                    el.span,
                                    format!("`if` and `else` branches have different types: `{tt}` and `{et}`"),
                                )
                                .help("both branches must evaluate to the same type"));
                                Type::Hole
                            }
                        }
                    }
                }
            }
            ExprKind::Match(scrut, arms) => {
                let st = self.expr(scrut);
                let mut result: Option<Type> = None;
                for arm in arms {
                    self.scopes.push(HashMap::new());
                    self.const_in_pattern(&arm.pat);
                    self.pattern(&arm.pat, &st);
                    if let Some(g) = &arm.guard {
                        let gt = self.expr(g);
                        self.expect(&Type::Bool, &gt, g.span);
                    }
                    let t = self.expr_with(&arm.body, expected);
                    self.pop_scope();
                    result = Some(match &result {
                        None => t,
                        Some(prev) => match join(prev, &t) {
                            Some(j) => j,
                            None => {
                                self.err(Diag::new(
                                    "E0102",
                                    arm.body.span,
                                    format!("match arms have different types: `{prev}` and `{t}`"),
                                )
                                .help("every arm must evaluate to the same type"));
                                prev.clone()
                            }
                        },
                    });
                }
                self.exhaustive(&st, arms, scrut.span);
                result.unwrap_or(Type::Unit)
            }
            ExprKind::Try(inner) => {
                let t = self.expr(inner);
                if let (Some(kind), None) = (self.ctx.contract, self.ctx.lambda_base) {
                    self.err(Diag::new("E0304", e.span, format!("`?` cannot be used in a `{kind}` clause"))
                        .help("a contract is a plain Bool condition; test the value with `is_some`, `is_ok` or `match`"));
                    return match t {
                        Type::Res(ok, _) => *ok,
                        Type::Opt(x) => *x,
                        _ => Type::Hole,
                    };
                }
                if self.ctx.lambda_base.is_some() {
                    self.err(Diag::new("E0502", e.span, "`?` cannot be used inside a lambda")
                        .help("handle the value with `match` inside the lambda, or use a `for` loop in the enclosing function"));
                    return match t {
                        Type::Res(ok, _) => *ok,
                        Type::Opt(x) => *x,
                        _ => Type::Hole,
                    };
                }
                let ret = self.ctx.ret.clone();
                let fname = self.ctx.name.clone();
                match t {
                    Type::Res(ok, er) => {
                        match &ret {
                            Type::Res(_, fe) => {
                                if !compatible(fe, &er) {
                                    self.err(Diag::new(
                                        "E0502",
                                        e.span,
                                        format!("`?` would propagate error type `{er}`, but `{fname}` returns error type `{fe}`"),
                                    )
                                    .help("convert the error first: `map_err(value, fn(e) => ...)?`"));
                                }
                            }
                            Type::Hole => {}
                            _ => self.err(Diag::new(
                                "E0502",
                                e.span,
                                format!("`?` on a `Result` needs the enclosing function to return `Result`, but `{fname}` returns `{ret}`"),
                            )
                            .help(format!(
                                "change the return type to `Result[{ret}, {er}]`, or handle the error here with `match`"
                            ))),
                        }
                        *ok
                    }
                    Type::Opt(inner_t) => {
                        if !matches!(ret, Type::Opt(_) | Type::Hole) {
                            self.err(Diag::new(
                                "E0502",
                                e.span,
                                format!("`?` on an `Option` needs the enclosing function to return `Option`, but `{fname}` returns `{ret}`"),
                            )
                            .help("turn `None` into an error with `ok_or(value, error)?`, or handle it with `match` or `unwrap_or(value, default)`"));
                        }
                        *inner_t
                    }
                    Type::Hole => Type::Hole,
                    other => {
                        self.err(Diag::new("E0502", e.span, format!("`?` only works on `Result` and `Option`, found `{other}`")));
                        Type::Hole
                    }
                }
            }
            ExprKind::List(items) => {
                let mut elem = Type::Hole;
                let want = match expected {
                    Some(Type::List(t)) => Some((**t).clone()),
                    _ => None,
                };
                for it in items {
                    let t = self.expr_with(it, want.as_ref());
                    match join(&elem, &t) {
                        Some(j) => elem = j,
                        None => self.err(Diag::new(
                            "E0101",
                            it.span,
                            format!("list elements must share one type: expected `{elem}`, found `{t}`"),
                        )),
                    }
                }
                list(elem)
            }
            ExprKind::Tuple(items) => {
                let want: Vec<Option<Type>> = match expected {
                    Some(Type::Tuple(ts)) if ts.len() == items.len() => ts.iter().cloned().map(Some).collect(),
                    _ => vec![None; items.len()],
                };
                let tys: Vec<Type> = items.iter().zip(&want).map(|(it, w)| self.expr_with(it, w.as_ref())).collect();
                if tys.is_empty() {
                    Type::Unit
                } else {
                    Type::Tuple(tys)
                }
            }
            ExprKind::Block(b) => self.block_with(b, true, expected),
        }
    }

    fn var(&mut self, name: &str, span: Span) -> Type {
        if let Some((t, _, _)) = self.lookup(name) {
            return t;
        }
        // A function used as a value.
        let wrap = |n: usize| {
            let ps: Vec<String> = (0..n).map(|i| ((b'a' + i as u8) as char).to_string()).collect();
            format!("fn({}) => {name}({})", ps.join(", "), ps.join(", "))
        };
        if let Some(s) = self.fns.get(name).cloned() {
            self.mention(name);
            if s.is_const {
                return s.ret;
            }
            if s.tparams.is_empty() {
                return Type::Fn(s.params.iter().map(|(_, t)| t.clone()).collect(), Box::new(s.ret), s.effects);
            }
            self.err(Diag::new("E0201", span, format!("generic function `{name}` cannot be used directly as a value"))
                .help(format!("wrap it in a lambda with typed parameters: `{}`", wrap(s.params.len()))));
            return Type::Hole;
        }
        if name == "len" || BUILTINS.contains(&name) {
            if let Some((ps, r, effs)) = builtin_sig(name) {
                let generic = ps.iter().chain([&r]).any(|t| any_ty(t, &|x| matches!(x, Type::Param(_))));
                if !generic && !matches!(r, Type::Hole) {
                    return Type::Fn(ps, Box::new(r), effs.iter().map(|s| s.to_string()).collect());
                }
                self.err(Diag::new("E0201", span, format!("built-in `{name}` cannot be used directly as a value"))
                    .help(format!("wrap it in a lambda: `{}`", wrap(ps.len()))));
            } else {
                self.err(Diag::new("E0201", span, format!("built-in `{name}` cannot be used directly as a value"))
                    .help(format!("wrap it in a lambda: `{}`", wrap(1))));
            }
            return Type::Hole;
        }
        let mut d = Diag::new("E0201", span, format!("unknown variable `{name}`")).label("not defined in this scope");
        let cands: Vec<String> =
            self.scopes.iter().flat_map(|s| s.keys().cloned()).chain(self.fns.keys().cloned()).collect();
        if let Some(s) = suggest(name, cands.iter().map(|s| s.as_str())) {
            d = d.help(format!("did you mean `{s}`?")).guess(span, s);
        }
        self.err(d);
        Type::Hole
    }

    /// Does a value of type `t` contain a function anywhere, also inside
    /// the fields of structs and the payloads of enums?
    fn holds_fn(&self, t: &Type, seen: &mut Vec<String>) -> bool {
        match t {
            Type::Fn(..) => true,
            Type::List(x) | Type::Opt(x) => self.holds_fn(x, seen),
            Type::Res(a, b) | Type::Map(a, b) => self.holds_fn(a, seen) || self.holds_fn(b, seen),
            Type::Tuple(xs) => xs.iter().any(|x| self.holds_fn(x, seen)),
            Type::Struct(n, xs) | Type::Enum(n, xs) => {
                if xs.iter().any(|x| self.holds_fn(x, seen)) {
                    return true;
                }
                if seen.contains(n) {
                    return false;
                }
                seen.push(n.clone());
                let fields: Vec<Type> = match (self.structs.get(n), self.enums.get(n)) {
                    (Some(d), _) => d.fields.iter().map(|(_, t)| t.clone()).collect(),
                    (_, Some(d)) => d.variants.iter().flat_map(|v| v.1.clone()).collect(),
                    _ => vec![],
                };
                fields.iter().any(|f| self.holds_fn(f, seen))
            }
            _ => false,
        }
    }

    fn binary(&mut self, op: BinOp, lt: &Type, rt: &Type, span: Span) -> Type {
        use Type::*;
        let hole = matches!(lt, Hole) || matches!(rt, Hole);
        let is_fn = self.holds_fn(lt, &mut Vec::new()) || self.holds_fn(rt, &mut Vec::new());
        let result = match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => match (lt, rt) {
                (Int, Int) => Some(Int),
                (Float, Float) => Some(Float),
                (Str, Str) if op == BinOp::Add => Some(Str),
                (Hole, Hole) => Some(Hole),
                (Hole, t) | (t, Hole) if matches!(t, Int | Float) || (*t == Str && op == BinOp::Add) => Some(t.clone()),
                _ => None,
            },
            BinOp::Eq | BinOp::Ne if is_fn => None,
            BinOp::Eq | BinOp::Ne => join(lt, rt).map(|_| Bool),
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => match (lt, rt) {
                (Int, Int) | (Float, Float) | (Str, Str) => Some(Bool),
                _ if hole => Some(Bool),
                _ => None,
            },
            BinOp::And | BinOp::Or => match (lt, rt) {
                (Bool | Hole, Bool | Hole) => Some(Bool),
                _ => None,
            },
        };
        match result {
            Some(t) => t,
            None => {
                let mut d = Diag::new(
                    "E0104",
                    span,
                    format!("operator `{}` cannot be applied to `{lt}` and `{rt}`", op.symbol()),
                );
                d = match (lt, rt) {
                    _ if is_fn => d.help("function values cannot be compared or combined with operators, also not inside lists, tuples or structs"),
                    (Int, Float) | (Float, Int) => {
                        d.help("Worm never mixes Int and Float implicitly; convert with `to_float(...)` or `to_int(...)`")
                    }
                    (Str, _) | (_, Str) if op == BinOp::Add => {
                        d.help("build strings with interpolation: `\"{a}{b}\"`, or convert with `str(...)`")
                    }
                    (List(_), List(_)) if op == BinOp::Add => d.help("join lists with `concat(a, b)`"),
                    (Opt(_), _) | (_, Opt(_)) => d.help("unwrap the Option first with `match`, `unwrap_or` or `?`"),
                    (Res(..), _) | (_, Res(..)) => d.help("unwrap the Result first with `match` or `?`"),
                    (Var(_), _) | (_, Var(_)) => d.help(
                        "a type parameter supports only `==` and `!=`; take the operation as a function argument, e.g. `less: Fn(T, T) -> Bool`",
                    ),
                    _ => d,
                };
                self.err(d);
                if op.is_comparison() || matches!(op, BinOp::And | BinOp::Or) {
                    Bool
                } else {
                    Hole
                }
            }
        }
    }

    fn positional(&mut self, what: &str, args: &[Arg]) -> Vec<Type> {
        let mut tys = Vec::new();
        for a in args {
            self.no_name(what, a);
            tys.push(self.expr(&a.value));
        }
        tys
    }

    fn no_name(&mut self, what: &str, a: &Arg) {
        if let Some((n, sp)) = &a.name {
            self.err(Diag::new("E0204", *sp, format!("{what} takes positional arguments, found named argument `{n}`"))
                .help("named arguments are only used to construct structs")
                .fix(Span::new(sp.start, a.value.span.start), ""));
        }
    }

    fn arity(&mut self, what: &str, expected: usize, found: usize, span: Span) -> bool {
        if expected != found {
            self.err(Diag::new(
                "E0204",
                span,
                format!("{what} takes {expected} argument(s), but {found} were given"),
            ));
            false
        } else {
            true
        }
    }

    /// Check `args` against parameter types that may contain inference
    /// variables; returns the instantiated return type and the bindings.
    fn apply(&mut self, what: &str, params: &[Type], ret: &Type, nvars: usize, args: &[Arg], span: Span) -> (Type, Binds) {
        let mut binds: Binds = self.pre_binds.take().filter(|b| b.len() == nvars).unwrap_or_else(|| vec![None; nvars]);
        let open = std::mem::take(&mut self.open_call);
        let mut ebinds: Vec<(String, Vec<String>)> = Vec::new();
        self.ebinds.clear();
        if !self.arity(what, params.len(), args.len(), span) {
            self.positional(what, args);
            return (subst(ret, &binds), binds);
        }
        // Lambdas last: their parameter types often come from the other
        // arguments, wherever those stand (`apply(fn(x) => x + 1, 41)`).
        let is_lambda = |a: &Arg| matches!(a.value.kind, ExprKind::Lambda { .. });
        let order = args.iter().enumerate().filter(|(_, a)| !is_lambda(a)).chain(args.iter().enumerate().filter(|(_, a)| is_lambda(a)));
        for (p, arg) in order.map(|(i, a)| (&params[i], a)) {
            self.no_name(what, arg);
            let declared = p;
            let opened;
            let p = if open {
                opened = open_effects(p);
                &opened
            } else {
                p
            };
            let a = match &arg.value.kind {
                ExprKind::Lambda { .. } => {
                    let expected = subst(p, &binds);
                    self.lambda(&arg.value, Some(&expected))
                }
                // A constructor is built as the type the parameter asks for.
                ExprKind::CtorCall { .. } | ExprKind::Take(_) => {
                    let expected = subst(declared, &binds);
                    self.expr_with(&arg.value, Some(&expected))
                }
                _ => self.expr(&arg.value),
            };
            if open {
                bind_effects(declared, &a, &mut ebinds);
            }
            if !unify(p, &a, &mut binds) {
                let expected = subst(declared, &binds);
                let mut d = Diag::new("E0101", arg.value.span, format!("{what} expects `{expected}` here, found `{a}`"))
                    .label(format!("this is `{a}`"));
                if let Some(h) = Self::mismatch_hint(&expected, &a) {
                    d = d.help(h);
                }
                self.err(d);
            }
        }
        // The callee's effect variables are replaced in its *declared* return
        // type, before type parameters are filled in: what the caller put
        // into a `T` keeps the caller's own effects and effect variables.
        let ret = if open { subst(&subst_effects(ret, &ebinds), &binds) } else { subst(ret, &binds) };
        self.ebinds = ebinds;
        (ret, binds)
    }

    fn use_effects(&mut self, callee: &str, effects: &[String], at_span: Span) {
        for eff in effects {
            if self.ctx.lambda_base.is_some() {
                // Creating a lambda performs nothing; the effect becomes part
                // of the lambda's type and is checked where it is called.
                if !self.ctx.lambda_used.contains(eff) {
                    self.ctx.lambda_used.push(eff.clone());
                }
                continue;
            }
            let cur = self.ctx.name.clone();
            if self.ctx.effects.contains(eff) && self.ctx.contract.is_none() {
                continue;
            }
            if let Some(kind) = self.ctx.contract {
                self.err(Diag::new(
                    "E0304",
                    at_span,
                    format!("`{kind}` clauses must be pure, but `{callee}` performs effect `{eff}`"),
                ));
            } else if self.in_const {
                self.err(Diag::new(
                    "E0304",
                    at_span,
                    format!("the value of constant `{cur}` must be pure, but `{callee}` performs effect `{eff}`"),
                )
                .help(format!("a constant is computed without effects; make it a function instead: `fn {cur}() -> ... ! {eff} {{ ... }}`")));
            } else if !self.ctx.reported.contains(eff) {
                self.ctx.reported.push(eff.clone());
                let what = if self.ctx.is_test { "test" } else { "function" };
                let text = if self.ctx.has_effects { format!(", {eff}") } else { format!(" ! {eff}") };
                // An effect variable gets no fix, so it leaves the signature as it is.
                self.ctx.has_effects |= !is_evar(eff);
                let mut at = Span::new(self.ctx.sig_end, self.ctx.sig_end);
                let mut text = text;
                if let Some(rt) = self.ret_fn.take() {
                    // `-> Fn(A) -> B ! io` would give the effect to the returned
                    // function type: parenthesise that type first.
                    if let Some(ty) = self.src.get(rt.start..rt.end) {
                        at = Span::new(rt.start, self.ctx.sig_end.max(rt.end));
                        text = format!("({ty}) ! {eff}");
                    }
                }
                let d = Diag::new(
                    "E0301",
                    at_span,
                    format!("`{callee}` performs effect `{eff}`, but {what} `{cur}` does not declare it"),
                )
                .label(format!("effect `{eff}` used here"));
                self.err(if is_evar(eff) {
                    // No machine fix: `! e` is only valid when a parameter has it.
                    d.help(format!(
                        "`{eff}` is an effect variable: \"whatever a callback does\". If it belongs to a parameter of `{cur}`, add `! {eff}` to the signature of `{cur}`. A function with an effect variable adapts to its arguments only when called by its name; held in a variable it does not, so call it directly or wrap it: `fn(x: Int) => name(x, ...)`"
                    ))
                } else {
                    d.help(format!(
                        "add `! {eff}` to the signature of `{cur}`, or keep `{cur}` pure and move this call to its caller"
                    ))
                    .fix(at, text)
                });
            }
        }
    }

    fn ctor(&mut self, name: &str, span: Span) -> Type {
        if name == "None" {
            return opt(Type::Hole);
        }
        if matches!(name, "Some" | "Ok" | "Err") {
            self.err(Diag::new("E0204", span, format!("`{name}` needs its argument here"))
                .help(format!("to pass it as a function, wrap it: `fn(x) => {name}(x)`")));
            return Type::Hole;
        }
        if name == "Map" {
            self.err(Diag::new("E0204", span, "write `Map()` to create an empty map").fix(Span::new(span.end, span.end), "()"));
            return map_of(Type::Hole, Type::Hole);
        }
        if let Some((en, idx)) = self.variants.get(name).cloned() {
            let def = &self.enums[&en];
            let n = def.variants[idx].1.len();
            let targs = vec![Type::Hole; def.tparams.len()];
            if n > 0 && def.tparams.is_empty() {
                // A variant with a payload is a function from the payload to the enum.
                return Type::Fn(def.variants[idx].1.clone(), Box::new(Type::Enum(en, vec![])), vec![]);
            }
            if n > 0 {
                let xs: Vec<String> = (0..n).map(|i| if n == 1 { "x".to_string() } else { format!("x{i}") }).collect();
                let xs = xs.join(", ");
                self.err(Diag::new("E0204", span, format!("variant `{name}` takes {n} argument(s)"))
                    .help(format!("write `{name}(...)`; to pass it as a function, wrap it: `fn({xs}) => {name}({xs})`")));
            }
            return Type::Enum(en, targs);
        }
        if let Some(def) = self.structs.get(name) {
            let tmpl: Vec<String> = def.fields.iter().map(|(f, _)| format!("{f}: ...")).collect();
            let targs = vec![Type::Hole; def.tparams.len()];
            self.err(Diag::new("E0204", span, format!("`{name}` is a struct; construct it with its fields"))
                .help(format!("write `{name}({})`", tmpl.join(", "))));
            return Type::Struct(name.to_string(), targs);
        }
        self.unknown_ctor(name, span);
        Type::Hole
    }

    fn unknown_ctor(&mut self, name: &str, span: Span) {
        let mut d = Diag::new("E0202", span, format!("unknown type or variant `{name}`"));
        if self.variants.keys().chain(self.structs.keys()).any(|k| k.contains(crate::diag::PRIVATE_MARK) && plain(k) == name) {
            self.err(d.help(format!("`{name}` exists in another file, but it is `private` there")));
            return;
        }
        let cands: Vec<String> = self
            .variants
            .keys()
            .chain(self.structs.keys())
            .cloned()
            .chain(["Some", "None", "Ok", "Err", "Map"].iter().map(|s| s.to_string()))
            .filter(|k| !k.contains(crate::diag::PRIVATE_MARK))
            .collect();
        if self.enums.contains_key(name) {
            let vs: Vec<&str> = self.enums[name].variants.iter().map(|(v, _)| v.as_str()).collect();
            d = d.help(format!("`{name}` is an enum; use one of its variants directly: {}", vs.join(", ")));
        } else if let Some(s) = suggest(name, cands.iter().map(|s| s.as_str())) {
            d = d.help(format!("did you mean `{s}`?")).guess(span, s);
        }
        self.err(d);
    }

    /// What an expected `Name[...]` type says about the type parameters:
    /// only arguments that are completely known.
    fn known_targs(expected: Option<&Type>, name: &str, n: usize) -> Binds {
        let open = |t: &Type| any_ty(t, &|x| matches!(x, Type::Hole | Type::Param(_)) || matches!(x, Type::Fn(_, _, e) if e.iter().any(|e| is_evar(e) || e == ANY_EFFECT)));
        match expected {
            Some(Type::Struct(en, targs) | Type::Enum(en, targs)) if en == name && targs.len() == n => {
                targs.iter().map(|t| if open(t) { None } else { Some(t.clone()) }).collect()
            }
            _ => vec![None; n],
        }
    }

    fn ctor_call(&mut self, name: &str, name_span: Span, args: &[Arg], base: Option<&Expr>, span: Span, expected: Option<&Type>) -> Type {
        if let Some(b) = base {
            if !self.structs.contains_key(name) {
                self.expr(b);
                self.err(Diag::new("E0204", b.span, format!("`..` update only works when building a struct, and `{name}` is not one")));
            }
        }
        match name {
            "Some" | "Ok" | "Err" => {
                let tys = self.positional(&format!("`{name}`"), args);
                if !self.arity(&format!("`{name}`"), 1, tys.len(), span) {
                    return Type::Hole;
                }
                let t = tys[0].clone();
                return match name {
                    "Some" => opt(t),
                    "Ok" => res(t, Type::Hole),
                    _ => res(Type::Hole, t),
                };
            }
            "None" => {
                self.positional("`None`", args);
                self.err(Diag::new("E0204", span, "`None` takes no arguments").fix(Span::new(name_span.end, span.end), ""));
                return opt(Type::Hole);
            }
            "Map" => {
                let tys = self.positional("`Map`", args);
                if !tys.is_empty() {
                    self.err(Diag::new("E0204", span, "`Map()` creates an empty map and takes no arguments")
                        .help("add entries afterwards: `m[key] = value`"));
                }
                return map_of(Type::Hole, Type::Hole);
            }
            _ => {}
        }
        if let Some(def) = self.structs.get(name).cloned() {
            let template = format!(
                "{name}({})",
                def.fields.iter().map(|(f, _)| format!("{f}: ...")).collect::<Vec<_>>().join(", ")
            );
            let mut binds: Binds = Self::known_targs(expected, name, def.tparams.len());
            let mut seen: Vec<String> = Vec::new();
            let mut quiet = false;
            if let Some(b) = base {
                // `Name(..old, field: new)`: every field not listed comes from `old`.
                quiet = true;
                match self.expr(b) {
                    Type::Struct(n, targs) if n == name => {
                        for (i, t) in targs.into_iter().enumerate() {
                            binds[i] = Some(t);
                        }
                    }
                    Type::Hole => {}
                    other => self.err(Diag::new(
                        "E0101",
                        b.span,
                        format!("`..` needs a `{name}` value to copy from, found `{other}`"),
                    )),
                }
            }
            for a in args {
                let field = a.name.as_ref().and_then(|(n, _)| def.fields.iter().find(|(f, _)| f == n));
                let want = field.map(|(_, ft)| inst(ft, &def.tparams));
                let vt = match &want {
                    Some(w) => {
                        let expected = subst(w, &binds);
                        self.expr_with(&a.value, Some(&expected))
                    }
                    None => self.expr(&a.value),
                };
                match (&a.name, want) {
                    (None, _) => quiet = true,
                    (Some((n, sp)), Some(w)) => {
                        if seen.contains(n) {
                            self.err(Diag::new("E0204", *sp, format!("field `{n}` is given more than once")));
                        }
                        seen.push(n.clone());
                        if !unify(&w, &vt, &mut binds) {
                            let expected = subst(&w, &binds);
                            let mut d = Diag::new(
                                "E0101",
                                a.value.span,
                                format!("field `{n}` of `{name}` is `{expected}`, found `{vt}`"),
                            )
                            .label(format!("this is `{vt}`"));
                            if let Some(h) = Self::mismatch_hint(&expected, &vt) {
                                d = d.help(h);
                            }
                            self.err(d);
                        }
                    }
                    (Some((n, sp)), None) => {
                        let mut d = Diag::new("E0205", *sp, format!("struct `{name}` has no field `{n}`"));
                        d = match suggest(n, def.fields.iter().map(|(f, _)| f.as_str())) {
                            Some(s) => d.help(format!("did you mean `{s}`?")).guess(*sp, s),
                            None => d.help(format!("write `{template}`")),
                        };
                        self.err(d);
                        quiet = true; // suppress the "missing fields" follow-up
                    }
                }
            }
            if args.iter().any(|a| a.name.is_none()) {
                self.err(Diag::new("E0204", span, format!("struct `{name}` must be constructed with named fields"))
                    .help(format!("write `{template}`")));
            } else if !quiet {
                let missing: Vec<&str> =
                    def.fields.iter().map(|(f, _)| f.as_str()).filter(|f| !seen.iter().any(|s| s == f)).collect();
                if !missing.is_empty() {
                    self.err(Diag::new(
                        "E0204",
                        span,
                        format!("missing field(s) in `{name}(...)`: {}", missing.join(", ")),
                    )
                    .help(format!("write `{template}`")));
                }
            }
            let targs = (0..def.tparams.len()).map(|i| subst(&Type::Param(i), &binds)).collect();
            return Type::Struct(name.to_string(), targs);
        }
        if let Some((en, idx)) = self.variants.get(name).cloned() {
            let def = self.enums[&en].clone();
            let ftys: Vec<Type> = def.variants[idx].1.iter().map(|t| inst(t, &def.tparams)).collect();
            self.pre_binds = Some(Self::known_targs(expected, &en, def.tparams.len()));
            let (_, binds) = self.apply(&format!("variant `{name}`"), &ftys, &Type::Unit, def.tparams.len(), args, span);
            let targs = (0..def.tparams.len()).map(|i| subst(&Type::Param(i), &binds)).collect();
            return Type::Enum(en, targs);
        }
        for a in args {
            self.expr(&a.value);
        }
        self.unknown_ctor(name, name_span);
        Type::Hole
    }

    fn call(&mut self, name: &str, name_span: Span, args: &[Arg], method: bool, span: Span) -> Type {
        // 0. `value.field(args)` where no function is called `field`: call
        //    the function stored in that field.
        if method
            && !self.fns.contains_key(name)
            && !BUILTINS.contains(&name)
            && !matches!(self.lookup(name), Some((Type::Fn(..), _, _)))
        {
            let before = self.diags.len();
            if let Type::Struct(sn, targs) = self.expr(&args[0].value) {
                let def = self.structs.get(&sn).cloned().unwrap_or_default();
                let field = def.fields.iter().find(|(f, _)| f == name).map(|(_, t)| subst_vars(t, &def.tparams, &targs));
                if let Some(Type::Fn(ps, r, effs)) = field {
                    let (t, _) = self.apply(&format!("field `{name}`"), &ps, &r, 0, &args[1..], span);
                    self.use_effects(name, &effs, name_span);
                    return t;
                }
            }
            self.diags.truncate(before); // not a field call: report it as an ordinary call below
        }
        // 1. A local variable holding a function value.
        if let Some((Type::Fn(ps, r, effs), _, _)) = self.lookup(name) {
            let (t, _) = self.apply(&format!("`{name}`"), &ps, &r, 0, args, span);
            self.use_effects(name, &effs, name_span);
            return t;
        }
        // 2. `len` is overloaded.
        let user = self.fns.contains_key(name);
        if name == "len" && !user {
            let tys = self.positional("`len`", args);
            if self.arity("`len`", 1, tys.len(), span)
                && !matches!(tys[0], Type::List(_) | Type::Str | Type::Map(..) | Type::Hole)
            {
                self.err(Diag::new(
                    "E0101",
                    args[0].value.span,
                    format!("`len` works on `List[T]`, `Str` and `Map[K, V]`, found `{}`", tys[0]),
                ));
            }
            return Type::Int;
        }
        // 3. Top-level functions, then built-ins.
        if name == "main" && name_span.start > self.root_end {
            self.positional("`main`", args);
            self.err(Diag::new("E0203", name_span, "an imported file cannot call `main`")
                .help("`main` is the entry point of the program being run; move the shared code into a function with another name"));
            return Type::Hole;
        }
        let what = format!("function `{name}`");
        if self.fns.contains_key(name) {
            self.mention(name);
        }
        if let Some(s) = self.fns.get(name).filter(|s| s.is_const).cloned() {
            for a in args {
                self.expr(&a.value);
            }
            let mut d = Diag::new("E0204", name_span, format!("`{name}` is a constant, not a function"))
                .label("called here");
            d = match (&s.ret, args.is_empty()) {
                (Type::Fn(..), _) => d.help(format!("it holds a function: call that with `({name})(...)`")),
                (_, true) => d.help(format!("write just `{name}`")).fix(Span::new(name_span.end, self.src[name_span.end..].find(')').map_or(name_span.end, |i| name_span.end + i + 1)), String::new()),
                _ => d.help(format!("write just `{name}`; a constant takes no arguments")),
            };
            self.err(d);
            return if matches!(s.ret, Type::Fn(..)) { Type::Hole } else { s.ret };
        }
        let (params, ret, effects, nvars): (Vec<Type>, Type, Vec<String>, usize) =
            if let Some(s) = self.fns.get(name) {
                let tp = &s.tparams;
                (s.params.iter().map(|(_, t)| inst(t, tp)).collect(), inst(&s.ret, tp), s.effects.clone(), tp.len())
            } else if let Some((p, r, e)) = builtin_sig(name) {
                (p, r, e.iter().map(|s| s.to_string()).collect(), 3)
            } else {
                self.positional(&what, args);
                let mut d = Diag::new("E0203", name_span, format!("unknown function `{name}`"));
                let cands: Vec<String> = self
                    .fns
                    .keys()
                    .filter(|k| !k.contains(crate::diag::PRIVATE_MARK))
                    .cloned()
                    .chain(BUILTINS.iter().map(|s| s.to_string()))
                    .chain(self.scopes.iter().flat_map(|s| s.iter().filter(|(_, v)| matches!(v.ty, Type::Fn(..))).map(|(k, _)| k.clone())))
                    .collect();
                let private_elsewhere = self.fns.keys().any(|k| k.strip_prefix(name).is_some_and(|r| r.starts_with(crate::diag::PRIVATE_MARK)));
                if private_elsewhere {
                    d = d.help(format!("a function `{name}` exists in another file, but it is `private` there"));
                } else if self.lookup(name).is_some() {
                    d = d.help(format!("`{name}` is a variable, but it does not hold a function"));
                } else if let Some(s) = suggest(name, cands.iter().map(|s| s.as_str())) {
                    d = d.help(format!("did you mean `{s}`?")).guess(name_span, s);
                } else {
                    d = d.help("run `worm spec` for the list of built-in functions");
                }
                self.err(d);
                return Type::Hole;
            };
        self.open_call = true;
        let (t, binds) = self.apply(&what, &params, &ret, nvars, args, span);
        // A `Map` whose key type was inferred here must be a legal one too.
        fn bad_map_key(t: &Type) -> Option<Type> {
            let all = |ts: &[Type]| ts.iter().find_map(bad_map_key);
            match t {
                Type::Map(k, v) => {
                    if !matches!(**k, Type::Int | Type::Str | Type::Bool | Type::Hole | Type::Var(_)) {
                        return Some((**k).clone());
                    }
                    bad_map_key(v)
                }
                Type::List(x) | Type::Opt(x) => bad_map_key(x),
                Type::Res(x, y) => bad_map_key(x).or_else(|| bad_map_key(y)),
                Type::Struct(_, xs) | Type::Enum(_, xs) | Type::Tuple(xs) => all(xs),
                Type::Fn(ps, r, _) => all(ps).or_else(|| bad_map_key(r)),
                _ => None,
            }
        }
        let bad_key = params.iter().chain(std::iter::once(&ret)).find_map(|p| bad_map_key(&subst(p, &binds)));
        if let Some(k) = bad_key {
            self.err(Diag::new("E0202", span, format!("`Map` keys must be `Int`, `Str` or `Bool`, found `{k}`"))
                .help("use one of those as the key, e.g. `str(value)`, or keep a list of pairs"));
        }
        let effects = subst_effect_list(&effects, &std::mem::take(&mut self.ebinds));
        if ORDERED.contains(&name) && !user {
            if let Some(Some(b)) = binds.first() {
                if !matches!(b, Type::Int | Type::Float | Type::Str | Type::Hole) {
                    let alt = if name == "sort" {
                        "use `sort_by(list, fn(a, b) => a.key < b.key)`"
                    } else {
                        "compare a field of the values instead"
                    };
                    self.err(Diag::new(
                        "E0101",
                        span,
                        format!("`{name}` works on `Int`, `Float` and `Str` values, found `{b}`"),
                    )
                    .help(alt));
                }
            }
        }
        if name == "abs" && !user {
            if let Some(Some(b)) = binds.first() {
                if !matches!(b, Type::Int | Type::Float | Type::Hole) {
                    self.err(Diag::new("E0101", span, format!("`abs` works on `Int` and `Float`, found `{b}`")));
                }
            }
        }
        self.use_effects(name, &effects, name_span);
        t
    }

    // ---------- patterns ----------

    fn pattern(&mut self, p: &Pattern, ty: &Type) {
        fn names<'p>(p: &'p Pattern, out: &mut Vec<(&'p str, Span)>) {
            match &p.kind {
                PatKind::Bind(n) if n != "_" => out.push((n, p.span)),
                PatKind::Tuple(subs) | PatKind::Variant(_, subs) => subs.iter().for_each(|s| names(s, out)),
                _ => {}
            }
        }
        let mut all = Vec::new();
        names(p, &mut all);
        for (i, (n, sp)) in all.iter().enumerate() {
            if all[..i].iter().any(|(m, _)| m == n) {
                self.err(Diag::new("E0206", *sp, format!("`{n}` is bound more than once in this pattern"))
                    .help("give each part its own name, or use `_` for parts you do not need"));
            }
        }
        self.pattern_inner(p, ty);
    }

    /// `match n { limit => ... }` would not compare with the constant
    /// `limit`: it would bind a new variable that matches everything.
    fn const_in_pattern(&mut self, p: &Pattern) {
        match &p.kind {
            PatKind::Bind(n) if self.lookup(n).is_none() && self.fns.get(n).is_some_and(|s| s.is_const) => {
                self.err(Diag::new("E0206", p.span, format!("`{n}` is a constant; a pattern cannot compare with it"))
                    .label("this would bind a new variable that matches anything")
                    .help(format!("compare in a guard: `x if x == {n} => ...`, or pick another name to bind the value")));
            }
            PatKind::Tuple(subs) | PatKind::Variant(_, subs) => subs.iter().for_each(|s| self.const_in_pattern(s)),
            _ => {}
        }
    }

    fn pattern_inner(&mut self, p: &Pattern, ty: &Type) {
        match &p.kind {
            PatKind::Wild => {}
            PatKind::Bind(n) => self.declare(n, ty.clone(), self.bind_mut),
            PatKind::Tuple(subs) => match ty {
                Type::Tuple(ts) if ts.len() == subs.len() => {
                    for (sp, t) in subs.iter().zip(ts) {
                        self.pattern_inner(sp, t);
                    }
                }
                Type::Hole => {
                    for sp in subs {
                        self.pattern_inner(sp, &Type::Hole);
                    }
                }
                other => {
                    self.err(Diag::new(
                        "E0402",
                        p.span,
                        format!("a tuple pattern with {} parts cannot match a value of type `{other}`", subs.len()),
                    ));
                    for sp in subs {
                        self.pattern_inner(sp, &Type::Hole);
                    }
                }
            },
            PatKind::Int(_) => self.pat_lit(&Type::Int, ty, p.span),
            PatKind::Str(_) => self.pat_lit(&Type::Str, ty, p.span),
            PatKind::Bool(_) => self.pat_lit(&Type::Bool, ty, p.span),
            PatKind::Variant(name, subs) => {
                let fields: Option<Vec<Type>> = match (name.as_str(), ty) {
                    (_, Type::Hole) => Some(vec![Type::Hole; subs.len()]),
                    ("Some", Type::Opt(t)) => Some(vec![(**t).clone()]),
                    ("None", Type::Opt(_)) => Some(vec![]),
                    ("Ok", Type::Res(t, _)) => Some(vec![(**t).clone()]),
                    ("Err", Type::Res(_, e)) => Some(vec![(**e).clone()]),
                    (_, Type::Enum(en, targs)) => match self.variants.get(name) {
                        Some((owner, idx)) if owner == en => {
                            let def = &self.enums[en];
                            Some(def.variants[*idx].1.iter().map(|t| subst_vars(t, &def.tparams, targs)).collect())
                        }
                        _ => None,
                    },
                    _ => None,
                };
                match fields {
                    Some(fs) => {
                        if fs.len() != subs.len() {
                            self.err(Diag::new(
                                "E0402",
                                p.span,
                                format!("pattern `{name}` has {} field(s), but {} were written", fs.len(), subs.len()),
                            )
                            .help(format!(
                                "write `{name}{}`",
                                if fs.is_empty() { String::new() } else { format!("({})", vec!["_"; fs.len()].join(", ")) }
                            )));
                        }
                        let arity_ok = fs.len() == subs.len();
                        for (i, sp) in subs.iter().enumerate() {
                            // With the wrong number of fields we cannot know which is which.
                            let t = if arity_ok { fs[i].clone() } else { Type::Hole };
                            self.pattern_inner(sp, &t);
                        }
                    }
                    None => {
                        let mut d = Diag::new("E0402", p.span, format!("pattern `{name}` does not match a value of type `{ty}`"));
                        let names = self.variant_names(ty);
                        if !names.is_empty() {
                            let plain: Vec<&str> = names.iter().map(|(n, _)| n.as_str()).collect();
                            d = match suggest(name, plain.iter().copied()) {
                                Some(s) => d.help(format!("did you mean `{s}`?")),
                                None => d.help(format!("possible patterns for `{ty}`: {}", plain.join(", "))),
                            };
                        }
                        self.err(d);
                        for sp in subs {
                            self.pattern_inner(sp, &Type::Hole);
                        }
                    }
                }
            }
        }
    }

    fn pat_lit(&mut self, lit: &Type, ty: &Type, span: Span) {
        if join(lit, ty).is_none() {
            self.err(Diag::new("E0402", span, format!("a `{lit}` pattern cannot match a value of type `{ty}`")));
        }
    }

    /// (variant name, number of fields) for types that can be matched by variant.
    fn variant_names(&self, ty: &Type) -> Vec<(String, usize)> {
        match ty {
            Type::Opt(_) => vec![("Some".into(), 1), ("None".into(), 0)],
            Type::Res(..) => vec![("Ok".into(), 1), ("Err".into(), 1)],
            Type::Bool => vec![("true".into(), 0), ("false".into(), 0)],
            Type::Enum(en, _) => self
                .enums
                .get(en)
                .map(|d| d.variants.iter().map(|(n, f)| (n.clone(), f.len())).collect())
                .unwrap_or_default(),
            _ => vec![],
        }
    }

    fn irrefutable(p: &Pattern) -> bool {
        match &p.kind {
            PatKind::Wild | PatKind::Bind(_) => true,
            PatKind::Tuple(subs) => subs.iter().all(Self::irrefutable),
            _ => false,
        }
    }

    /// The constructors of a type, with their field types; `None` for types
    /// with unboundedly many values (Int, Str, ...).
    fn ctors(&self, ty: &Type) -> Option<Vec<(String, Vec<Type>)>> {
        match ty {
            Type::Opt(t) => Some(vec![("Some".into(), vec![(**t).clone()]), ("None".into(), vec![])]),
            Type::Res(t, e) => Some(vec![("Ok".into(), vec![(**t).clone()]), ("Err".into(), vec![(**e).clone()])]),
            Type::Bool => Some(vec![("true".into(), vec![]), ("false".into(), vec![])]),
            Type::Tuple(ts) => Some(vec![("(".into(), ts.clone())]),
            Type::Enum(en, targs) => self.enums.get(en).map(|d| {
                d.variants
                    .iter()
                    .map(|(n, f)| (n.clone(), f.iter().map(|t| subst_vars(t, &d.tparams, targs)).collect()))
                    .collect()
            }),
            _ => None,
        }
    }

    /// Pattern-matrix exhaustiveness: returns values (as pattern text, one
    /// per column) that no row matches. With `all`, one witness per
    /// constructor of the first column; otherwise at most one.
    fn witnesses(&self, tys: &[Type], rows: &[Vec<&Pattern>], all: bool, fuel: &mut usize) -> Vec<Vec<String>> {
        if tys.is_empty() {
            return if rows.is_empty() { vec![vec![]] } else { vec![] };
        }
        if *fuel == 0 {
            return vec![];
        }
        *fuel -= 1;
        let open = |p: &Pattern| matches!(p.kind, PatKind::Wild | PatKind::Bind(_));
        // A row of catch-alls handles everything that is left.
        if rows.iter().any(|r| r.iter().all(|p| open(p))) {
            return vec![];
        }
        let prepend = |head: &str, ws: Vec<Vec<String>>| -> Vec<Vec<String>> {
            ws.into_iter()
                .map(|w| {
                    let mut o = vec![head.to_string()];
                    o.extend(w);
                    o
                })
                .collect()
        };
        // A column nobody looks into (or of unknown type) cannot matter.
        if matches!(tys[0], Type::Hole) || rows.iter().all(|r| open(r[0])) && !rows.is_empty() {
            let rest: Vec<Vec<&Pattern>> = rows.iter().map(|r| r[1..].to_vec()).collect();
            return prepend("_", self.witnesses(&tys[1..], &rest, false, fuel));
        }
        let Some(cs) = self.ctors(&tys[0]) else {
            // Infinitely many values: only rows with a catch-all head help.
            let rest: Vec<Vec<&Pattern>> = rows.iter().filter(|r| open(r[0])).map(|r| r[1..].to_vec()).collect();
            return prepend("_", self.witnesses(&tys[1..], &rest, false, fuel));
        };
        let mut out = Vec::new();
        for (name, ftys) in &cs {
            let k = ftys.len();
            fn fit(subs: &[Pattern], k: usize) -> Vec<&Pattern> {
                (0..k).map(|i| subs.get(i).unwrap_or(&WILD)).collect()
            }
            let mut spec: Vec<Vec<&Pattern>> = Vec::new();
            for row in rows {
                let head: Option<Vec<&Pattern>> = match &row[0].kind {
                    PatKind::Wild | PatKind::Bind(_) => Some(vec![&WILD; k]),
                    PatKind::Variant(n, subs) if n == name => Some(fit(subs, k)),
                    PatKind::Tuple(subs) if name == "(" => Some(fit(subs, k)),
                    PatKind::Bool(b) if b.to_string() == *name => Some(vec![]),
                    _ => None,
                };
                if let Some(mut h) = head {
                    h.extend_from_slice(&row[1..]);
                    spec.push(h);
                }
            }
            let mut sub_tys = ftys.clone();
            sub_tys.extend_from_slice(&tys[1..]);
            if let Some(w) = self.witnesses(&sub_tys, &spec, false, fuel).into_iter().next() {
                let head = if name == "(" {
                    format!("({})", w[..k].join(", "))
                } else if k == 0 {
                    name.clone()
                } else {
                    format!("{name}({})", w[..k].join(", "))
                };
                let mut o = vec![head];
                o.extend_from_slice(&w[k..]);
                out.push(o);
                if !all {
                    break;
                }
            }
        }
        out
    }

    fn exhaustive(&mut self, ty: &Type, arms: &[Arm], span: Span) {
        if matches!(ty, Type::Hole) {
            return;
        }
        // An arm with a guard may not run, so it proves nothing about coverage.
        let rows: Vec<Vec<&Pattern>> = arms.iter().filter(|a| a.guard.is_none()).map(|a| vec![&a.pat]).collect();
        let mut fuel = 200_000;
        let missing: Vec<String> =
            self.witnesses(std::slice::from_ref(ty), &rows, true, &mut fuel).into_iter().map(|w| w.join(", ")).collect();
        if fuel == 0 && missing.is_empty() {
            // Never accept what could not be verified.
            self.err(Diag::new("E0401", span, "this `match` has too many combinations to verify that every value is handled")
                .help("add a catch-all arm `_ => ...`, or match on fewer values at once"));
            return;
        }
        if missing.is_empty() {
            return;
        }
        if missing.iter().all(|m| m == "_") {
            self.err(Diag::new("E0401", span, format!("a `match` on `{ty}` cannot list every value"))
                .help("add a catch-all arm: `_ => ...`"));
            return;
        }
        let arms_text: Vec<String> = missing.iter().map(|m| format!("{m} => ...")).collect();
        self.err(Diag::new("E0401", span, format!("this `match` does not handle: {}", missing.join(", ")))
            .label(format!("this is `{ty}`"))
            .help(format!("add the missing arm(s): {}", arms_text.join("  |  "))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = include_str!("../SPEC.md");

    #[test]
    fn spec_documents_every_builtin() {
        for b in BUILTINS {
            assert!(builtin_sig(b).is_some() || *b == "len", "`{b}` has no signature");
            assert!(SPEC.contains(&format!("{b}(")), "SPEC.md does not document built-in `{b}`");
        }
    }

    #[test]
    fn spec_documents_every_error_code() {
        let sources = [
            include_str!("check.rs"),
            include_str!("parser.rs"),
            include_str!("lexer.rs"),
            include_str!("interp.rs"),
            include_str!("main.rs"),
        ];
        for src in sources {
            for (i, _) in src.match_indices('"') {
                let rest = &src[i + 1..];
                let is_code = rest.len() > 6
                    && (rest.starts_with('E') || rest.starts_with('R'))
                    && rest[1..5].bytes().all(|c| c.is_ascii_digit())
                    && rest.as_bytes()[5] == b'"';
                if is_code {
                    assert!(SPEC.contains(&rest[..5]), "SPEC.md does not document error code {}", &rest[..5]);
                }
            }
        }
    }

    #[test]
    fn every_effect_is_documented() {
        for e in EFFECTS {
            assert!(SPEC.contains(&format!("`{e}`")), "SPEC.md does not mention effect `{e}`");
        }
    }
}
