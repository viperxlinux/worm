# Worm

A programming language for the AI era: small, statically typed, designed to be
**written, checked and repaired by AI agents** — and easy for people to read.

```worm
struct Account { owner: Str, balance: Int }

enum TxError { Insufficient(Int), InvalidAmount }

fn withdraw(acc: Account, amount: Int) -> Result[Account, TxError] {
    if amount <= 0 { return Err(InvalidAmount) }
    if amount > acc.balance { return Err(Insufficient(amount - acc.balance)) }
    var next = acc              // a copy; `acc` stays unchanged
    next.balance -= amount
    Ok(next)
}

fn main() ! io {                // `! io`: the function may write to the console
    match withdraw(Account(owner: "Ana", balance: 100), 30) {
        Ok(acc) => print("balance: {acc.balance}")
        Err(Insufficient(n)) => print("short by {n}")
        Err(InvalidAmount) => print("invalid amount")
    }
}

test "no overdraft" {
    assert withdraw(Account(owner: "a", balance: 10), 25) == Err(Insufficient(15))
}
```

## Why another language

Today's languages were designed for people who type. An AI agent has different
weak points: it does not see the screen, it works in "write → check → repair"
loops, and it makes different mistakes than a person does. Worm starts from
four rules:

1. **One obvious way.** Few constructs, no overloading, no implicit
   conversions. Fewer choices mean fewer hallucinations.
2. **Nothing hidden.** Effects (`! io`), errors (`Result`), absence (`Option`)
   and mutability (`var`) are visible in the code and checked by the compiler.
3. **Values, not references.** Every value is copied on assignment (cheaply,
   copy-on-write). No aliasing, no lifetimes, no borrow checker, no `null`.
   Rust's memory safety without the part agents lose time on.
4. **The compiler is a collaborator.** Every error has a stable code, an exact
   position, an explanation and, where possible, a fix that can be applied
   automatically. `worm check --json` reports them as structured data, and
   `worm fix` applies them.

The whole language reference fits in one file, [SPEC.md](SPEC.md), which
`worm spec` prints — an agent loads it into context and can write Worm with no
other training.

## Quick start

```sh
cargo build --release               # no external dependencies
./target/release/worm run   examples/hello.worm
./target/release/worm test  examples/bank.worm
./target/release/worm check examples/inventory.worm --json
./target/release/worm spec          # the full reference
```

| Command | What it does |
|---------|--------------|
| `worm check f.worm [--json]` | checks types, effects and exhaustive `match`; reports all errors at once |
| `worm fix f.worm` | applies the safe fixes (those that do not change meaning) and checks again |
| `worm run f.worm [--allow io,fs:DIR] [--max-steps N]` | runs the program; `--allow` limits effects (and the directory for files), `--max-steps` stops endless loops, `--copies` shows where shared lists or maps were copied |
| `worm test f.worm [--json] [--all]` | runs the `test` blocks (`--all`: also those in imported files) |
| `worm fmt f.worm [--check]` | canonical indentation and blank lines; never changes the content of a line |
| `worm outline f.worm` | only types, signatures, effects and contracts — a map of the code for an agent's context |
| `worm spec` | prints the language reference |

## What the language has now (v0.12)

- types: `Int`, `Float`, `Bool`, `Str`, `List[T]`, `Map[K, V]`, `Option[T]`,
  `Result[T, E]`, tuples, structs and enums (generic too), functions as values;
- exhaustive `match` with nested patterns and guards, `?` for error
  propagation; a discarded `Result` or any other discarded value is a compile
  error, and so is a variable that is never read;
- generic functions, lambdas with inference (and destructuring:
  `fn((k, v)) => ...`), UFCS (`xs.map(f)` is `map(xs, f)`), struct update
  `Point(..p, x: 5)`;
- **an effect system**: a function without `!` is guaranteed pure; effects are
  part of function types (`Fn(Str) -> Unit ! io`); higher-order functions are
  effect-polymorphic (`fn each(xs, f: Fn(T) -> Unit ! e) ! e`), so `map(xs, f)`
  has exactly the effects of `f`; `worm run --allow` refuses a program that
  asks for more than it was granted;
- **contracts** `requires` / `ensures`, which say at run time *who* was wrong
  (the caller or the function), and tests that check them:
  `test "rejects zero" fails R0004 { ... }`;
- value semantics without hidden copies: the last use of a variable *moves*
  the value, so `ys = add(ys, x)` through a user function does not copy the
  list, and the programmer writes nothing for it (no `move`, no `&mut`);
  moves also track fields (`Box(..b, items: push(b.items, x))`), and
  `worm run --copies` shows the lines where something shared was copied anyway;
- raw backtick strings for JSON and prompts: `` `{"tool": "add"}` ``;
- file-level constants (`const max_cols: Int = 702`): typed, pure, computed
  once, and checked for self-dependence;
- multi-file programs (`import "lib/vec2.worm"`), with `private fn`,
  `private const`, `private struct` and `private enum` visible only in their
  own file;
- tests in the language (`test "..." { assert ... }`), with both values shown
  on failure;
- **safe execution of code written by someone else**: `--allow fs:DIR` limits
  files to one directory, `--max-steps N` stops infinite loops;
- **two backends that must agree**: programs run on a register bytecode VM
  (1.3x to 5.5x faster than the tree walker it replaced: about 4x on
  recursive calls and list loops, 5x on arithmetic loops, 1.5x to 2x on the
  agent-written test suites, and little where built-ins and allocation
  dominate; see `bench/`), and
  `--tree` runs the reference tree-walking interpreter; the two are compared
  on generated programs, output and error text alike;
- diagnostics with a stable code, position, explanation and fix; `worm fix`
  applies only the fixes marked safe, while guesses (typos) remain suggestions.

## Tested with agents, not just claimed

The language was put to the test by AI agents that **had never seen it** and
had only `worm spec` and the compiler:

| Round | What they wrote | Result |
|-------|-----------------|--------|
| 1 | 10 programs (binary tree, calculator, RPN, matrices, JSON, ledger…) | 7 of 10 compiled and passed their tests on the first attempt |
| 2 | an interpreter in 4 files, 985 lines, 28 tests | every file green on the first attempt |
| 2 | ~300 hostile programs, written to break the compiler | 13 defects found (among them an escape in the effect system through generics), all fixed and pinned in tests |
| 3 | a tool orchestrator (JSON parser, tool registry, plan executor), 1085 lines, 34 tests | a single compile error over the whole run, zero failing tests |
| 3 | changes to the round 2 interpreter by a *different* agent, starting only from `worm outline` | 3 changes, each green on the second check; 0 files read in full |
| 3 | ~500 hostile programs on v0.4 | 17 defects (two effect escapes: lambda capture at `x.f()` and the variance of function parameters), fixed and pinned in tests |
| 4 | ~950 hostile programs on v0.5 (effect variables, sandbox, formatter) | 16 findings: two effect escapes (an effect variable lost through a generic call; `?` ignored the effects in the error type), an escape from `--allow fs:DIR` through a dangling symlink, an oversized `match` accepted unchecked; all fixed and pinned in tests. Variance, value semantics and name resolution held |
| 5 | a task scheduler with dependencies (generic priority queue, parser, cycle detection, timeline over N workers), 1273 lines in 5 files, 65 tests | 900 lines passed `check` on the first attempt; 2 compile errors in total (both `"}"` in a string, now allowed); it revealed that lists passed through user functions were copied on every call (80,000 insertions: 11 s) — fixed by moving at last use (now 0.04 s) |
| 5 | ~560 hand-written hostile programs + ~5,500 automatic mutations on v0.6 | no effect escape (~190 attempts) and none from the sandbox (~75 paths); 15 findings fixed: a panic (an inferred `Map` key of a disallowed type), unbounded printing/comparison of values with shared parts, false errors after a broken signature, a pure function rejected where the generic had fixed a type with effects |
| 6 | a dedicated attack on last-use moves: ~600 hand-written probes + ~16,000 random programs compared with the version without moves | no defect; 17 common shapes still quadratic → the analysis was rewritten as a liveness analysis (22 of 28 measured shapes became linear), validated on 28,500 random programs; appending to a text in a loop became linear too |
| 7 | a spreadsheet engine (formulas, dependencies, cycles, incremental recalculation, CSV), 1915 lines in 6 files, 67 tests | 4 compile errors in total, all fixed on the first try from the message; a chain of 20,000 formulas evaluated in 0.9 s; it showed three natural shapes that copied a whole map at every step → moves now track struct fields (nested too), `fold` no longer copies its accumulator, and `update(m, k, default, f)`, `private` types and `worm run --copies` were added |
| 7 | ~500 hostile probes + ~29,600 random programs on v0.8 (liveness analysis, texts extended in place, generics) | moves and texts held with no defect; one real effect escape: through the arguments of user generic structs and enums, a pure `main` could print (partly old, partly introduced in v0.8) → the compiler now computes the variance of every type parameter: where the parameter is only read (`Cell[T]`), a pure function is still accepted in place of one with effects; where it is received by a stored function (`Sink[T]`), the effects must match exactly; 10 shapes pinned in `tests/fixtures/sound_generic.worm` |
| 8 | ~450 hostile probes + ~59,000 generated programs on v0.10 (moves on fields and computed indexes, texts extended in place, the new effect rule, `private` types) | no wrong value, no effect escape, no crash; 12,000 unsafe programs all rejected and all their correct twins accepted; fixed: a "safe" `worm fix` repair that broke the signature, a `private` type with a reserved name, texts in list elements assigned plainly |
| 9 | a dedicated attack on the variance rule: 2,024 hand-written probes + 116,000 generated programs that must be rejected (each with a twin proving that the attack path really runs) | no effect escape, no crash; all 116,000 rejected, all 111,025 correct twins accepted; a few overly cautious rejections remain (argument order in a generic call, struct update that widens effects) |

The programs written by agents are kept in `tests/corpus/` (with minimal
adaptations: sample file paths and a few types made `private`) and run on
every `cargo test`; the defects found are in `tests/fixtures/sound*.worm`.
Every round changed the language: that is where tuples, guards,
`test ... fails`, `worm outline`, "safe" fixes, effect variables, raw strings
and the messages for Rust habits (`let mut`, `::`, `|x|`, `Point { }`) come
from.

## Worm versus Rust, honestly

| | Rust | Worm |
|---|------|------|
| Memory safety | borrow checker, lifetimes | value semantics; there are no references |
| Side effects | invisible in the signature | declared (`! io, fs`) and checked |
| Compile errors | text for people | text + JSON + automatic fixes |
| Language size | large | one page of specification |
| Speed | native code, very fast | **bytecode VM**, about the speed of CPython: `fib(30)` in ~0.07 s, 3 million loop iterations in ~0.04 s |
| Data copies | controlled explicitly (`&`, `&mut`, `clone`) | implicit in the semantics, but removed automatically: the last use of a variable or field moves the value |
| Ecosystem | huge | none |

Worm is not "better than Rust" in performance or maturity and will not be any
time soon. Its bet is a different one: a language in which an agent writes
correct code in fewer attempts, and in which a person can see at a glance what
the program is allowed to do.

## Project layout

```
src/lexer.rs    tokenizing, end-of-line rules
src/parser.rs   recursive parser, error recovery
src/ast.rs      the syntax tree and the liveness analysis (move at last use)
src/fmt.rs      the formatter (`worm fmt`)
src/check.rs    types, generics, effects, exhaustiveness
src/interp.rs   values (copy-on-write), built-ins and the reference tree-walking interpreter (`--tree`)
src/vm.rs       the default backend: a compiler to register bytecode and its virtual machine
src/obj.rs      struct and enum values: counter, name and fields in one allocation (the interpreter's only `unsafe`)
src/diag.rs     diagnostics: text, JSON, fixes
src/main.rs     the command line
SPEC.md         the language reference
examples/       complete programs, with expected output (.out)
bench/          small benchmarks; `bench/run.sh` times both backends
tests/          end-to-end tests, files with expected errors, programs written by agents (corpus/)
```

`cargo test` runs all the examples and checks the error codes in
`tests/fixtures/`.

## What comes next

- named modules (today there is only `private` on functions, constants,
  structs and enums; whatever is public stays global);
- the `net`, `time` and `rand` effects, and primitives for calls to AI models,
  typed and controlled through effects;
- more speed: a value is 16 bytes and a struct or enum value is a single
  allocation; what is left is a struct keeping its field names beside its
  fields, and after that native code;
- known limits, documented in `SPEC.md`: running out of memory stops the whole
  run (R0014), including the remaining tests; an effect variable is not filled
  in inside the parameter type of another callback; taking a list out of a map
  and putting it back through separate calls (`get` then `insert`) copies the
  list (`worm run --copies` shows the line).
