# Worm language reference (v0.12)

Worm is a small, statically typed language designed to be **written, checked
and repaired by AI agents**. This file is the whole language. `worm spec`
prints it, so an agent can load it into context before writing code.

Design rules:

1. **One obvious way.** Few constructs, no overloading, no implicit conversions.
2. **Nothing hidden.** Effects (`! io`), errors (`Result`), absence (`Option`)
   and mutability (`var`) are all visible in the source.
3. **Values, not references.** Every value is copied on assignment (cheaply,
   copy-on-write). No aliasing, no lifetimes, no borrow checker, no null.
4. **The compiler is a collaborator.** Every error has a stable code, an exact
   position, a help text and, where possible, a machine-applicable fix.

## Tooling

```
worm check file.worm [--json]     report every type error at once
worm fix   file.worm              apply the safe fixes in place, then re-check
worm run   file.worm [--json] [--allow io,fs:DIR] [--max-steps N] [--copies] [--tree] [-- args...]
worm test  file.worm [--json] [--all] [--allow ...] [--max-steps N] [--copies] [--tree]     run the `test` blocks
worm fmt   file.worm [--check]    canonical indentation and blank lines (never changes a line's content)
worm outline file.worm            signatures, effects, contracts and test names only
worm spec                         print this reference
```

`--json` prints `{"ok": bool, "diagnostics": [...]}` (on stdout for `check`
and `test`; on stderr for `run`, whose stdout belongs to the program). Each diagnostic has
`code`, `severity`, `message`, `file`, `line`, `col`, `end_line`, `end_col`,
`label`, `help`, `trace` (the call chain, for runtime errors) and an optional
`fix` (`line`/`col`, `start`/`end` byte offsets, `replacement`, and `safe`). A fix with
`"safe": true` cannot change the meaning of the program (adding a declared
effect, `let` to `var`, ...) and is what `worm fix` applies; `"safe": false`
marks a guess such as a typo correction, which you should confirm yourself.
Exit code is 0 on success, 1 on errors, 2 on bad usage.

Programs run on a bytecode virtual machine. `--tree` runs the same program on
the reference tree-walking interpreter instead: slower, and by definition the
same output, errors and traces (a difference between the two is a bug in
Worm, not in your program).

`worm outline` is the cheap way to learn an existing program (including its
imports) before changing it: it prints every type and every function header
with its comment, effects and contracts, and no bodies.

Errors are reported together, in reading order: every bad character (E0001),
at most one parse error per top-level item (E0002), and every type error. A
syntax or lexical error inside a function or test body spoils only that body
and does not hide type errors elsewhere; only a damaged declaration (a broken
signature, `struct` or `enum`) postpones type checking until it is repaired.
Top-level declarations start in column 0; the parser relies on that to find
the next one after a missing `}`. `worm fmt` refuses a file with syntax errors.

## Lexical rules

- Comments: `// to end of line`.
- **No semicolons.** A statement ends at the end of its line. A line continues
  when it is inside `()` or `[]`, when it ends with an operator or `,`, or when
  the next line starts with `.`, `else` or `{`.
- Names starting with a lowercase letter or `_` are variables and functions.
  Names starting with an uppercase letter are types and enum variants.
- Strings use double quotes and interpolate with braces: `"total: {a + b}"`.
  Escapes: `\n \t \r \0 \\ \" \{ \} \u{41}`. A literal `{` must be written `\{`; a
  `}` on its own is just the character. Strings cannot span lines.
- Raw strings use backticks and take every character literally (no escapes,
  no interpolation): `` `{"tool": "add", "args": [1, 2]}` ``. Use them for JSON,
  regex-like text and anything full of braces or quotes. One line; build
  longer text with `join([...], "\n")`.
- Reserved words: `fn let var if else match for in while return break continue
  struct enum test assert requires ensures import true false`.

## Types

| Type | Values |
|------|--------|
| `Int` | 64-bit signed integer. Overflow is a runtime error, never wraps. |
| `Float` | 64-bit float. Literals need a dot or an exponent: `1.0`, `2.5e-3`. |
| `Bool` | `true`, `false` |
| `Str` | Unicode text |
| `Unit` | "nothing"; what a function without `->` returns. Its one value is written `()`, as in `Ok(())`. |
| `(A, B)` | tuple: `(1, "x")`. Take it apart with `let (n, s) = pair` or `match`. |
| `List[T]` | `[1, 2, 3]` |
| `Map[K, V]` | `Map()`; keys are `Int`, `Str` or `Bool`; iterates in key order |
| `Option[T]` | `Some(x)` or `None` |
| `Result[T, E]` | `Ok(x)` or `Err(e)` |
| `Fn(A, B) -> R` | function value; add `! io` if it has effects |
| structs, enums | user-defined, see below |

Digits may be grouped with `_` in number literals: `1_000_000`. A tuple has at
least two parts. Expressions, types and patterns nest at most 256 levels deep.

There are **no implicit conversions**: use `to_float(i)`, `to_int(f)`,
`str(x)`. `Int` and `Float` never mix in arithmetic.

## Declarations

Only `fn`, `const`, `struct`, `enum`, `test` and `import` may appear at top level, in any order.

```worm
struct Point { x: Int, y: Int }
struct Pair[A, B] { first: A, second: B }          // generic

enum Shape {
    Circle(Float)
    Rect(Float, Float)
    Empty
}
enum Tree[T] { Leaf, Node(Tree[T], T, Tree[T]) }   // generic, recursive

fn area(s: Shape) -> Float {
    match s {
        Circle(r) => 3.14159 * r * r
        Rect(w, h) => w * h
        Empty => 0.0
    }
}
```

- Struct values are built with **named fields in parentheses**:
  `Point(x: 1, y: 2)`. Fields are read with `p.x`.
- To copy a struct with some fields changed: `Point(..p, x: 5)`.
- Enum variants are used by their bare name: `Circle(2.0)`, `Empty`. Variant
  names are global and must be unique in the file.
- Parameters and return types are always annotated. Local variables are
  inferred.
- The value of a function is the value of the **last expression** in its body;
  `return` exits early.

### Constants

```worm
const max_cols: Int = 702
const origin: Point = Point(x: 0, y: 0)
const width: Int = max_cols * 2 + len(header)      // may use other constants
const header: List[Str] = ["name", "qty"]          // and functions, in any order
```

- A constant is a named value shared by the whole program: `const name: Type =
  value`. The type is always written. The name starts with a lowercase letter,
  like a variable (`const MAX: ...` is an error: capitalised names are types
  and variants), and it is used by that name alone: `max_cols`, not
  `max_cols()`.
- The value is any **pure** expression: literals, constructors, operators,
  calls to pure functions and other constants. An effect in it is an error
  (E0304); write a function instead.
- A constant never changes (assigning to it is E0207). Its value is copied
  like any other, so `var xs = header` followed by changes to `xs` leaves
  `header` as it was.
- It is computed once, the first time it is read, and kept. If computing it
  fails (an index out of bounds, a failed contract), that is a runtime error
  where it was first read.
- A constant may not depend on itself, directly or through functions and
  other constants (E0509).
- Constants and functions share one set of names. A local variable or
  parameter may reuse the name of a public constant, and then hides it.
  `private const` keeps a constant inside its file (see Modules).
- A `match` pattern cannot name a constant (E0206): `limit => ...` would bind
  a new variable. Compare in a guard: `n if n == limit => ...`.

## Statements

```worm
let x = 5                  // immutable
var total = 0              // mutable
let xs: List[Int] = []     // annotation needed when the type cannot be inferred
total = total + x          // also += -= *= /=
p.x = 3                    // field of a `var` struct
xs[0] = 9                  // element of a `var` list (index must exist)
m["key"] = 1               // entry of a `var` map (inserts or replaces)

if x > 3 { ... } else if x > 1 { ... } else { ... }
while total < 10 { ... }
for item in xs { ... }             // lists only
for i in range(0, 10) { ... }      // 0, 1, ..., 9
for k in keys(m) { ... }
break
continue
return value
assert total == 10                 // prints both sides when it fails
let _ = might_fail()               // explicitly discard a value
let (q, r) = divmod(17, 5)         // destructure a tuple
for (i, x) in enumerate(xs) { ... }
```

- A name may be declared again (`let x = 1` then `let x = 2`): the new one
  shadows the old one.
- **Every value must be used.** An expression statement whose value is not
  `Unit` is an error (E0507; E0501 for a `Result`). In particular
  `xs.push(4)` alone is rejected: write `xs = xs.push(4)`.
- `for` iterates over a snapshot of the list; changing the list inside the
  loop does not affect the iteration.
- An `if` without `else` is a statement and has no value.
- `while true { ... }` without a `break` never ends normally, so a function
  may end with it and `return` from inside.

Parameters, `let` bindings, loop variables and pattern bindings are immutable.

## Expressions

- Arithmetic `+ - * / %` and unary `-x` (same numeric type on both sides; `+` also joins two
  `Str`), comparison `== != < <= > >=`, logic `&& || !`.
- `==` works on every type that contains no function and compares
  structurally. (Inside generic code `T == T` is allowed; if `T` turns out to
  be a function, two values are equal only when they are the same function.)
  `< <= > >=` work on `Int`, `Float` and `Str` (strings compare by Unicode
  code point, so `c >= "0" && c <= "9"` works, but prefer `is_digit(c)`).
- Integer division truncates toward zero: `-7 / 2 == -3`, `-7 % 2 == -1`.
- There is no character type: a character is a one-character `Str`
  (`chars("ab") == ["a", "b"]`).
- `if` and `match` are expressions; both branches / all arms must have the same
  type: `let sign = if n < 0 { -1 } else { 1 }`.
- `a.f(b)` is exactly `f(a, b)` (any function, built-in or yours). Use it for
  chains: `text.trim().split(",").map(fn(s) => upper(s))`. Only when no
  function is called `f` (a top-level function, a built-in, or a local
  variable holding a function) and `a` is a struct with a function-typed
  field `f` does it call that field. To call the field regardless, write
  `(a.f)(b)`.
- Any expression that yields a function can be called: `make_adder(2)(3)`,
  `handlers[0](x)`.
- Indexing `xs[i]` and `m[key]` is a runtime error (R0003 / R0010) when the
  index or key is missing. Use `get(m, key)` for an `Option`.

### match

```worm
match value {
    0 => "zero"                       // literals: Int, Str, Bool
    n => "other {n}"                  // a name binds anything; `_` ignores
}
match shape {
    Circle(r) => r
    Rect(w, _) => w
    Empty => { log_it()               // a block arm
               0.0 }
}
```

There are no list or struct patterns (use a guard, `first(xs)`, or field
access). Patterns nest and can mix literals, tuples and variants:

```worm
match (cmd, arg) {
    ("add", Some(n)) => total + n
    ("add", None) => total
    (_, _) => 0
}
match n {
    0 => "zero"
    x if x < 0 => "negative"         // a guard: the arm is taken only if it holds
    _ => "positive"                  // guarded arms do not count as covering a case
}
match lookup(key) {
    Some(Dot(0)) => "the origin"     // Int, Str and Bool literals; not Float
    Some(Dot(_)) => "a dot"
    Some(_) => "another shape"
    None => return "nothing"         // an arm may also be `return`, `break`, `continue`,
                                     // `assert` or an assignment (`Some(d) => total += d`)
}
```

A `match` must be exhaustive: the checker names a value that no arm handles
(E0401), also through nested patterns. Matching on `Int` or `Str` needs a
final `_ =>` or name arm.

### Errors: Option, Result and `?`

```worm
fn parse_pair(text: Str) -> Result[Point, Str] {
    let parts = split(text, ",")
    if len(parts) != 2 { return Err("expected x,y") }
    let x = parse_int(parts[0])?      // on Err: return that Err immediately
    let y = parse_int(parts[1])?
    Ok(Point(x: x, y: y))
}
```

- `result?` unwraps `Ok`, or returns the `Err` from the enclosing function,
  which must return a `Result` with the **same error type**. To change the
  error type first: `map_err(result, fn(e) => MyError(e))?`.
- `option?` unwraps `Some`, or returns `None` from the enclosing function,
  which must return an `Option`. To use it in a `Result` function:
  `ok_or(option, "message")?`.
- A `Result` that is computed and not used is a compile error (E0501).
- There are no exceptions. `panic("message")` aborts the program.

### Functions as values

```worm
let double = fn(x: Int) => x * 2          // lambda
let big = filter(xs, fn(x) => x > 10)     // parameter types inferred from context
let total = fold(xs, 0, fn(acc, x) => acc + x)
let trimmed = map(lines, trim)            // a named function is a value too
let tokens = map(numbers, Num)            // so is a data-carrying variant of your own (non-generic) enum
let labels = map(pairs, fn((name, n)) => "{name}={n}")   // a tuple parameter can be unpacked

fn apply_twice[T](x: T, f: Fn(T) -> T) -> T { f(f(x)) }
fn scaler(k: Float) -> Fn(Float) -> Float { fn(x) => x * k }
```

- A lambda body is one expression, or a block: `fn(x) => { ...; value }`.
- A lambda bound with a plain `let` needs parameter types
  (`let f = fn(x: Int) => x + 1`); elsewhere they are inferred
  from where the lambda is used (the other arguments of the call, in any
  order; the declared return type; the element type of a list). A parameter that is not
  needed is written `_`: `map(xs, fn(_) => 0)`.
- Generic built-ins such as `print` or `len` are not values themselves; wrap
  them: `fn(x) => print(x)`.
- Lambdas **capture variables by value** at creation; they cannot assign to
  outer variables, and cannot use `return` or `?`.
- Generic functions declare type parameters in brackets: `fn first[T](...)`.
  A value of type `T` supports only `==`/`!=`; pass other operations in as
  functions (`less: Fn(T, T) -> Bool`).

## Effects

A function that touches the outside world must say so after `!`:

```worm
fn load(path: Str) -> Result[Str, Str] ! fs { read_file(path) }
fn main() ! io, fs { ... }
```

| Effect | Built-ins |
|--------|-----------|
| `io` | `print`, `read_line` |
| `fs` | `read_file`, `write_file` |
| `env` | `args` |
| `net`, `time`, `rand` | reserved |

- A function may only call functions whose effects it declares (E0301; the fix
  adds the effect to the signature). So a function **without `!` is pure**: same
  arguments, same result, no side effects.
- Function types carry effects: `Fn(Str) -> Unit ! io`. A pure function fits
  where an effectful one is expected, not the reverse. The same holds
  inside your own generic types when the type parameter is only stored and
  read (`struct Cell[T] { v: T }`: a `Cell[Fn(Int) -> Int]` is usable as a
  `Cell[Fn(Int) -> Int ! io]`, so `[Cell(v: pure_fn), Cell(v: io_fn)]` is one
  list). Where the parameter is something the value *accepts*
  (`struct Sink[T] { put: Fn(T) -> Int }`), the effects must match exactly;
  a constructor takes its type from an annotation, parameter, return type or
  field, so `let s: Sink[Fn(Int) -> Int ! io] = Sink(put: f)` works. Do not
  put an effect variable inside the arguments of your own generic type (the
  declaration is accepted, but no call fits it). In a generic call the first
  argument fixes the type parameter: `pick(io_cell, pure_cell)` works,
  `pick(pure_cell, io_cell)` does not (annotate the pure one, or swap them).
  *Creating* a lambda
  performs nothing; its effects are checked where it is called. As a return
  type, put an effectful function type in parentheses so the `!` is not
  ambiguous: `fn logger() -> (Fn(Str) -> Unit ! io) { fn(s) => print(s) }`. 
- **Effect variables.** A higher-order function usually does not care what
  its callback does. Write a single lowercase letter for "whatever effects the
  function passed in has":

  ```worm
  fn each[T](xs: List[T], f: Fn(T) -> Unit ! e) ! e {
      for x in xs { f(x) }
  }
  ```

  `each(names, shout)` then needs `io` exactly when `shout` does, and
  `each(xs, fn(x) => ...)` with a pure lambda is pure. Inside `each`, `e` is
  opaque: `f` cannot be passed where a pure function is required. The built-in
  `map`, `filter`, `fold`, `any`, `all`, `find`, `sort_by` and `map_err` are
  declared this way, so `map(xs, fn(x) => print(x))` is allowed in a function
  that declares `! io`. Effect variables belong to function signatures (not
  to struct fields), and a function's own `! e` must be the effect of one of
  its parameters. A function with an effect variable adapts to its
  arguments only when called by name: stored in a variable (`let g = each`)
  it keeps the bare `e`, which nothing outside can supply, so call it
  directly or wrap it in a lambda with concrete types. An effect variable
  works for callbacks the function calls itself; inside the parameter type of
  another callback (`f: Fn(Fn() -> Unit ! e) -> Unit`) the declaration is
  accepted but `e` is not filled in, so calls with an effectful callback are
  rejected.
- `worm run --allow io` refuses to start a program whose `main` needs more
  than the granted effects (`--allow none` grants nothing: a pure run); without `--allow`, `main` gets exactly what it
  declares. `worm test --allow ...` fails tests that need more.
  `worm check --json` reports `main_effects`.
- Two more limits make it safe to run code you did not write:
  `--allow fs:DIR` grants `fs` only for files under `DIR` (anything else stops
  with R0013; a link that points nowhere is never followed), and
  `--max-steps N` stops a run with R0012 after `N` function calls and loop
  iterations, so an endless loop cannot hang you. In `worm test` the limit always applies (500,000,000 steps unless
  `--max-steps` says otherwise) and every test
  gets its own `N`. Bulk work also counts, at 16 items per step: built-ins that walk or
  copy a large list or text, comparing large values with `==`, and turning a
  value into text. It is a guard against runaway work, not an exact meter. `--allow` is given once, with at most one `fs:DIR`.
- Independent of any flag, a text is at most 256 MiB and a list built by
  `range` or `concat` at most 100,000,000 items (R0002).

## Contracts

```worm
fn withdraw(balance: Int, amount: Int) -> Int
    requires amount > 0
    requires amount <= balance
    ensures result >= 0
{
    balance - amount
}
```

`requires` is checked on entry (R0004: the *caller* is wrong, and the error
points at the call and shows the arguments). `ensures` is checked on exit with
`result` bound to the return value (R0005: the *function* is wrong). Contract
expressions must be pure.

`ensures` is checked on every way out of the function that produces a
value, including an early `return`. Contracts are always on; an expensive
`ensures` costs its time on every call, so keep them cheap or put the heavy
check in a test. A contract may call `private` functions and still guards
calls from other files.

## Tests

```worm
test "withdraw keeps the rest" {
    assert withdraw(10, 3) == 7
}
```

`worm test file.worm` runs every test and reports each failure with the
values of both sides of the failed comparison. Tests are pure unless they
declare effects: `test "reads config" ! fs { ... }`. Like `run`, `worm test`
grants each test what it declares unless `--allow` says otherwise.

To test that something is *refused*, name the runtime error the test must stop
with. This is how contracts and other failures are tested:

```worm
test "withdraw rejects a negative amount" fails R0004 {
    let _ = withdraw(10, -1)        // breaks `requires amount > 0`
}
```

Any code of the runtime error table except R0011 and R0014 can be named. Effects come after it:
`test "reads outside" fails R0013 ! fs { ... }`.

## Modules

```worm
import "lib/vec2.worm"        // path relative to the file containing the import
```

Imports are transitive (what an imported file imports is visible too) and a
file imported twice is loaded once. An import makes every top-level `fn`, `const`, `struct` and `enum` of that file
visible, as if it were written in this file. Names are global across the whole
program, so they (and test names) must be unique (E0206) -- except declarations
marked `private`: `private fn helper(...)`, `private const limit: Int = 10`, `private struct State { ... }`,
`private enum Mode { Plain, Quoted }` (its variants are private with it). They
exist only inside their own file: other files cannot name them and may declare
their own `helper`, `State` or `Plain`. Make everything that is not part of a
file's interface private. (A public function may still return a private type;
other files can pass such a value around, print it, compare it and read its
fields, but not name its type, build it or match
it. A variable cannot have the name of a private function or constant of its file.) Importing the same file twice, or in a
cycle, is harmless. An imported file may have its own `main` (a demo); only the
`main` of the file you run is the entry point. `worm test main.worm` runs only
the tests of `main.worm`, `worm test main.worm --all` also those of every
imported file; diagnostics and `worm fix` cover every imported file.

## Program entry

`fn main()` takes no parameters and returns `Unit` or `Result[Unit, E]`
(an `Err` makes the process exit with code 1).

## Built-in functions

Your own functions may reuse these names; yours win.

```
print(x: T) ! io                         read_line() -> Option[Str] ! io
eprint(x: T) ! io                        // like print, to standard error
read_file(path: Str) -> Result[Str, Str] ! fs
write_file(path: Str, text: Str) -> Result[Unit, Str] ! fs
args() -> List[Str] ! env   (after `--`, without the program name)
panic(message: Str) -> never returns

str(x: T) -> Str                         parse_int(s: Str) -> Result[Int, Str]
to_float(i: Int) -> Float                parse_float(s: Str) -> Result[Float, Str]
to_int(f: Float) -> Int   (truncates)

abs(x: T) -> T   (Int or Float)          min(a: T, b: T) -> T     max(a: T, b: T) -> T
sqrt(f: Float) -> Float                  pow(base: Float, exp: Float) -> Float
floor(f: Float) -> Float                 round(f: Float) -> Float

len(x) -> Int             (List, Str in characters, Map; for a Str it walks the
                          text, so call it once, not in a loop condition; to
                          scan a text use `for c in chars(s)`)
is_digit(s) is_alpha(s) is_space(s) -> Bool    (true if s is non-empty and every character fits)
ord(s: Str) -> Int   (code of the first character)        chr(code: Int) -> Str
trim(s) upper(s) lower(s) -> Str         chars(s: Str) -> List[Str]
trim_start(s) trim_end(s) -> Str         repeat(s: Str, n: Int) -> Str   ("" when n <= 0)
split(s: Str, sep: Str) -> List[Str]     join(parts: List[Str], sep: Str) -> Str
contains(s, part) starts_with(s, part) ends_with(s, part) -> Bool
replace(s: Str, from: Str, to: Str) -> Str
index_of(s: Str, part: Str) -> Option[Int]     (character position of the first occurrence)
fmt_float(f: Float, decimals: Int) -> Str      (`fmt_float(3.14159, 2) == "3.14"`)
pad_left(s: Str, width: Int, fill: Str) -> Str     pad_right(s, width, fill) -> Str
substr(s: Str, from: Int, to: Int) -> Str      (character positions, `to` excluded)

range(from: Int, to: Int) -> List[Int]   (`to` excluded)
push(xs: List[T], x: T) -> List[T]       concat(a: List[T], b: List[T]) -> List[T]
slice(xs: List[T], from: Int, to: Int) -> List[T]
first(xs: List[T]) -> Option[T]          last(xs: List[T]) -> Option[T]
pop(xs: List[T]) -> List[T]   (without its last element; R0003 if empty)
enumerate(xs: List[T]) -> List[(Int, T)] zip(a: List[T], b: List[U]) -> List[(T, U)]
reverse(xs: List[T]) -> List[T]          sort(xs: List[T]) -> List[T]   (Int, Float, Str)
sort_by(xs: List[T], less: Fn(T, T) -> Bool ! e) -> List[T] ! e     (stable)
map(xs: List[T], f: Fn(T) -> U ! e) -> List[U] ! e
filter(xs: List[T], keep: Fn(T) -> Bool ! e) -> List[T] ! e
fold(xs: List[T], start: U, f: Fn(U, T) -> U ! e) -> U ! e
any(xs, pred) all(xs, pred) -> Bool ! e  find(xs: List[T], pred: Fn(T) -> Bool ! e) -> Option[T] ! e

Map() -> Map[K, V]        (annotate: `var m: Map[Str, Int] = Map()`)
get(m: Map[K, V], key: K) -> Option[V]   has(m: Map[K, V], key: K) -> Bool
insert(m, key, value) -> Map[K, V]       remove(m, key) -> Map[K, V]
update(m: Map[K, V], key: K, default: V, f: Fn(V) -> V ! e) -> Map[K, V] ! e
    (replaces the entry by `f(entry)`, or by `f(default)` when the key is missing)
keys(m) -> List[K]        values(m) -> List[V]     entries(m) -> List[(K, V)]   (all in key order)

unwrap_or(o: Option[T], default: T) -> T
is_some(o) is_none(o) is_ok(r) is_err(r) -> Bool
ok_or(o: Option[T], error: E) -> Result[T, E]
ok(r: Result[T, E]) -> Option[T]          (drops the error: `unwrap_or(ok(parse_int(s)), 0)`)
map_err(r: Result[T, E], f: Fn(E) -> F ! e) -> Result[T, F] ! e
```

Functions that "change" a list or map return the new value:
`xs = push(xs, 4)` (this is optimised to an in-place update).

Details worth knowing: `range(5, 2)` is `[]`; `slice` and `substr` with a
range outside the value are runtime errors (R0003); `m[k] += 1` needs `k` to
exist (use `m[k] = unwrap_or(get(m, k), 0) + 1`, or
`m = update(m, k, 0, fn(n) => n + 1)`).

`print` and `"{...}"` show values as they are written in source, e.g.
`Point(x: 1, y: 2)`, `Some("a")`, `[1.0, 2.5]`, `(1, "a")`; a map prints as
`{"k": 1}` (display only: there is no map literal, build maps with `insert`); a
`Str` on its own is shown without quotes. A `Float` never looks like an Int:
`1.0`, `2.5`, `1e21`, `1e-7`, `inf`, `NaN`.

Float arithmetic follows IEEE 754 and never fails: `1.0 / 0.0` is `inf` and
`0.0 / 0.0` is `NaN` (only Int division by zero is R0001). `sort` puts `NaN`
last. `parse_int` accepts surrounding spaces and a leading `+` or `-`. `parse_float`
accepts the same plus a fraction and an exponent (`" -1.5e3 "`), and only
finite numbers written with digits (not `inf` or `nan`).
`pad_left`/`pad_right` use the first character of `fill`. `fmt_float` rounds
half to even on the binary value (`fmt_float(2.5, 0) == "2"`); `round` rounds
half away from zero. `range` refuses to build more than 100 million items, but
`for i in range(a, b)` counts without building a list, however far.

`x op= value` (`+=`, `-=`, `*=`, `/=`) evaluates the place once. Updates of
the form `xs = push(xs, v)`, `s.items = push(s.items, v)`,
`grid[i] = push(grid[i], v)` (the index may be a variable, a literal or
arithmetic on them such as `i % 2`, written the same on both sides; for
anything else, e.g. `g[len(g) - 1]` or `s.rows[s.cur]`, put the index in a
`let` first),
`s.index[key] = push(s.index[key], v)` (a list in
a map in a struct; the key must exist: `if !has(s.index, key) { s.index[key] = [] }`
first), `m = insert(m, k, v)` and `ys = concat(ys, zs)`
change the collection in place when nothing else holds it, so building a
collection in a loop is linear.

The same holds across your own functions, because a variable's **last use
moves** the value instead of sharing it: with
`fn add(xs: List[Int], x: Int) -> List[Int] { push(xs, x) }`, the loop
`ys = add(ys, i)` never copies the list, and neither does
`fn grow(b: Box, x: Int) -> Box { Box(..b, items: push(b.items, x)) }`. This
is invisible (no value can be observed after it moved) and needs nothing from
you. "Last use" is decided per path: a variable that is overwritten before
it is read again, or read only in another branch, is dead. It also works
through `match`, `?`, tuples, lambdas and loops (`st = step(st)`,
`let (a, n) = st`, `Some(v) => Some(push(v, x))`).

A value stays shared, so that writing to it copies it once, when:
- the variable is read again later (also by an `ensures` clause that names it
  or any field of it);
- its name is declared twice in one scope chain (`let xs = sort(xs)`: prefer
  `var xs` and `xs = sort(xs)`), or it is read inside a lambda that captured
  it (a lambda's own parameters and locals do move);
- a part is taken out of a collection and put back by separate calls:
  `let cur = unwrap_or(get(m, k), [])` then `m = insert(m, k, push(cur, v))`
  copies `cur` (the map still holds it); write
  `m = update(m, k, [], fn(cur) => push(cur, v))`, or `m[k] = push(m[k], v)`
  when the key is known to exist.

Struct fields are tracked one by one, at any depth: `Box(..b, items: push(b.items, x))`,
`let items = push(b.items, x)` followed by `Box(..b, items: items)`,
`Box(items: push(b.items, x), n: b.n)` and
`Deep(..d, a: Box(..d.a, items: push(d.a.items, x)))` all reuse the list when
`b` (or `d`) is not read afterwards. Reading the whole struct later
(`print(b)`, `f(b)`) keeps all of it shared.

To find a copy you did not intend, run with `--copies`: after the program (or
the tests) it lists the source lines that copied a shared list or map, with
the number of elements copied, largest first:

```
copies: 199990000 element(s) copied in 1 place(s); ...
     199990000 elements in    19999 copies  main.worm:11:26  m = insert(m, 0, push(cur, i))
```

In a struct update the new field values are evaluated before the base.

Texts grow the same way: `s = s + part`, `s += part` and `s = "{s}{part}"`
in a loop append in place, also for a text in a struct field, list element
or map value (`st.text += part`, `parts[i] = parts[i] + part`), so building a long text piece by piece is
linear.

## Error codes

Compile time (`worm check`):

| Code | Meaning |
|------|---------|
| E0001, E0002 | lexical / syntax error |
| E0101 | type mismatch |
| E0102 | `if` branches or `match` arms have different types |
| E0103 | type cannot be inferred; add an annotation |
| E0104 | operator not defined for these types |
| E0201, E0202, E0203 | unknown variable / type or variant / function |
| E0204 | wrong arguments (count, named vs positional, missing fields) |
| E0205 | unknown field |
| E0206 | duplicate or reserved name |
| E0207 | assignment to an immutable or captured variable, a function, a constant, or a temporary value |
| E0301 | effect not declared in the signature |
| E0302 | unknown effect name, or an effect variable used where it is not allowed |
| E0303 | effect not granted by `--allow` |
| E0304 | effect, `?` or `return` used inside a contract; effect in the value of a constant |
| E0401 | non-exhaustive `match` (or one with so many combinations that it cannot be verified: add `_ =>`) |
| E0402 | pattern does not fit the matched type |
| E0501 | unused `Result` |
| E0508 | a `let`/`var` variable that is never read (names starting with `_` are exempt); reported once the function has no other errors |
| E0507 | unused value (for example `xs.push(1)` without assigning the result) |
| E0502 | `?` used where it cannot propagate |
| E0503 | `break` / `continue` outside a loop |
| E0504 | `return` inside a lambda |
| E0505 | missing or invalid `main` |
| E0506 | imported file cannot be read |
| E0509 | a constant that depends on itself |

Run time (`worm run`, `worm test`):

| Code | Meaning |
|------|---------|
| R0001 | division by zero |
| R0002 | integer overflow, or a value too large to build (`range`, `concat`, `pad_left`, `chr`, a text over 256 MiB) |
| R0003 | list index, slice or substr out of bounds |
| R0004 | `requires` violated (the caller's fault) |
| R0005 | `ensures` violated (the function's fault) |
| R0006 | `assert` failed |
| R0007 | `panic` |
| R0008 | stack overflow: more than 100000 nested calls (ordinary recursive functions reach that depth; only bodies with very deeply nested expressions stop earlier) |
| R0009 | `main` returned `Err(e)`: prints `error: e` on standard error, exit code 1 |
| R0010 | map key not found |
| R0012 | step budget of `--max-steps` exhausted |
| R0013 | file access outside the directory granted with `--allow fs:DIR` |
| R0014 | out of memory: the whole run stops with exit code 1 and only this message (in `worm test` the remaining tests do not run, and `--json` prints no document); no position is reported |
| R0011 | a `test ... fails Rxxxx` ran to the end without that error |

## Coming from Rust, Python or TypeScript

| You might write | Worm |
|-----------------|------|
| `let mut x = 1;` | `var x = 1` |
| `i32`, `usize`, `f64`, `String`, `Vec<T>` | `Int`, `Float`, `Str`, `List[T]` |
| `Point { x: 1, y: 2 }` | `Point(x: 1, y: 2)` |
| `Shape::Circle(r)` | `Circle(r)` |
| `Point { x: 5, ..p }`, `{ ...p, x: 5 }` | `Point(..p, x: 5)` |
| `\|x\| x + 1`, `lambda x: x + 1`, `x => x + 1` | `fn(x) => x + 1` |
| `xs.push(4)` | `xs = push(xs, 4)` or `xs = xs.push(4)` |
| `'a'` (char) | `"a"`; test with `is_digit(c)`, `is_alpha(c)`; convert with `ord(c)`, `chr(n)` |
| `Ok(())`, `(a, b)`, `let (a, b) = t` | the same |
| `t.0`, `t[0]` on a tuple | `let (a, _) = t` |
| `format!("{} items", n)`, `f"{n} items"` | `"{n} items"` |
| `&T`, `&mut T`, lifetimes, `.clone()` | not needed: values are copied |
| `null`, `nil`, `None` checks | `Option[T]` + `match` / `unwrap_or` / `?` |
| `try` / `catch`, `raise` | `Result[T, E]` + `?` / `match` |
| `impl` / methods / classes | plain functions; call them as `value.f(args)` |
| `for i in 0..n` | `for i in range(0, n)` |
| `const MAX: usize = 10;`, `MAX = 10` at top level, `static` | `const max: Int = 10` |
