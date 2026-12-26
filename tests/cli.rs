//! End-to-end tests driving the `worm` binary.
//!
//! * every `examples/*.worm` must check, pass its tests, and print exactly
//!   `examples/<name>.out` when run;
//! * every `tests/fixtures/*.worm` starts with `// expect: CODE CODE ...`
//!   (compile errors, exact multiset) or `// expect-test: CODE ...` (codes of
//!   failing tests, in order).

use std::path::{Path, PathBuf};
use std::process::Command;

fn worm(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_worm")).args(args).output().expect("run worm");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn worm_files(dir: &str) -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    let mut v: Vec<PathBuf> = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().map_or(false, |x| x == "worm"))
        .collect();
    v.sort();
    v
}

/// Every `"code":"X"` in a JSON report, in order.
fn codes(json: &str) -> Vec<String> {
    json.split("\"code\":\"").skip(1).map(|s| s[..s.find('"').unwrap()].to_string()).collect()
}

#[test]
fn examples_check_test_and_run() {
    let files = worm_files("examples");
    assert!(!files.is_empty());
    for f in files {
        let p = f.to_str().unwrap();
        let (code, out, err) = worm(&["check", p]);
        assert_eq!(code, 0, "check {p}\n{out}{err}");
        let (code, out, err) = worm(&["test", p]);
        assert_eq!(code, 0, "test {p}\n{out}{err}");
        let expected = f.with_extension("out");
        if expected.exists() {
            let (code, out, err) = worm(&["run", p]);
            assert_eq!(code, 0, "run {p}\n{err}");
            assert_eq!(out, std::fs::read_to_string(&expected).unwrap(), "output of {p}");
        }
    }
}

/// The bytecode VM and the reference tree walker must print the same
/// things: output, test results, error messages, traces and the report of
/// hidden copies.
#[test]
fn both_backends_agree() {
    let mut files = worm_files("examples");
    files.extend(worm_files("tests/fixtures"));
    for dir in ["tests/corpus/tiny", "tests/corpus/tiny2", "tests/corpus/wq", "tests/corpus/sheet", "tests/corpus/orchestrator"] {
        files.push(Path::new(env!("CARGO_MANIFEST_DIR")).join(dir).join("main.worm"));
    }
    assert!(files.len() > 20);
    for f in files {
        let p = f.to_str().unwrap();
        if worm(&["check", p]).0 != 0 {
            continue; // fixtures with expected compile errors never run
        }
        for mode in ["run", "test"] {
            let vm = worm(&[mode, p, "--all", "--copies", "--max-steps", "50000000"]);
            let tree = worm(&[mode, p, "--all", "--copies", "--max-steps", "50000000", "--tree"]);
            assert_eq!(vm, tree, "`worm {mode} {p}` differs between the VM and --tree");
        }
    }
}

/// Calling a function kept in a field must not keep the whole value alive
/// during the call: on either backend, nothing is copied.
#[test]
fn field_call_copies_nothing() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/field_call.worm");
    for extra in [&[][..], &["--tree"][..]] {
        let mut args = vec!["run", p.to_str().unwrap(), "--copies"];
        args.extend(extra);
        let (code, out, err) = worm(&args);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "[0, 1, 2, 3, 4]\n");
        assert!(err.contains("no shared list or map was copied"), "{extra:?}: {err}");
    }
}

/// Programs written by AI agents that had only `worm spec` to go on, kept
/// exactly as first written. They must keep compiling and passing.
#[test]
fn agent_written_corpus_still_passes() {
    let files = worm_files("tests/corpus");
    assert!(files.len() >= 10);
    for f in files {
        let p = f.to_str().unwrap();
        let (code, out, err) = worm(&["check", p]);
        assert_eq!(code, 0, "check {p}\n{out}{err}");
        let (code, out, err) = worm(&["test", p]);
        assert_eq!(code, 0, "test {p}\n{out}{err}");
    }
}

/// A four-file interpreter an agent wrote from the spec alone (985 lines,
/// green on its first attempt).
#[test]
fn agent_written_project_still_passes() {
    let f = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/tiny/main.worm");
    let p = f.to_str().unwrap();
    let (code, out, err) = worm(&["test", p, "--all"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("28 passed, 0 failed"), "{out}");
    let (code, out, err) = worm(&["run", p]);
    assert_eq!(code, 0, "{out}{err}");
}

/// Round three: a tool orchestrator (JSON parser, tool registry, plan
/// runner; 1085 lines, one compile error on the way) and the older `tiny`
/// interpreter after another agent extended it. Only the output paths of the
/// orchestrator were changed, to point into `target/`.
#[test]
fn agent_written_orchestrator_still_passes() {
    for (dir, tests) in [("tests/corpus/orchestrator", "34 passed, 0 failed"), ("tests/corpus/tiny2", "41 passed, 0 failed"), ("tests/corpus/wq", "65 passed, 0 failed"), ("tests/corpus/sheet", "67 passed, 0 failed")] {
        let f = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir).join("main.worm");
        let p = f.to_str().unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_worm"))
            .args(["test", p, "--all"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("run worm");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(tests), "{dir}: {text}{}", String::from_utf8_lossy(&out.stderr));
        let (code, out, err) = worm(&["fmt", p, "--check"]);
        assert_eq!(code, 0, "{out}{err}");
    }
}

#[test]
fn fixtures_report_expected_codes() {
    let files = worm_files("tests/fixtures");
    assert!(!files.is_empty());
    for f in files {
        let p = f.to_str().unwrap();
        let src = std::fs::read_to_string(&f).unwrap();
        let first = src.lines().next().unwrap_or("");
        if let Some(rest) = first.strip_prefix("// expect:") {
            let mut want: Vec<String> = rest.split_whitespace().map(|s| s.to_string()).collect();
            let (code, out, _) = worm(&["check", p, "--json"]);
            let mut got = codes(&out);
            want.sort();
            got.sort();
            assert_eq!(got, want, "diagnostic codes for {p}\n{out}");
            assert_eq!(code, if want.is_empty() { 0 } else { 1 }, "exit code for {p}");
        } else if let Some(rest) = first.strip_prefix("// expect-test:") {
            let want: Vec<String> = rest.split_whitespace().map(|s| s.to_string()).collect();
            let (_, out, err) = worm(&["test", p, "--json"]);
            assert_eq!(codes(&out), want, "test failure codes for {p}\n{out}{err}");
        } else {
            panic!("{p}: first line must be `// expect: ...` or `// expect-test: ...`");
        }
    }
}

#[test]
fn fixes_are_machine_applicable() {
    // Applying the reported fix must make the program check cleanly.
    let dir = std::env::temp_dir().join(format!("worm-fix-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cases = [
        "fn helper() {\n    print(\"x\")\n}\n",
        "fn helper() ! fs {\n    print(\"x\")\n    let _ = read_file(\"a\")\n}\n",
        "fn f(total: Int) -> Int {\n    totl + 1\n}\n",
        "fn f() -> Int {\n    let x = 5;\n    x\n}\n",
        "fn f(x: int) -> Int {\n    x\n}\n",
        "fn f() ! io {\n    printn(\"x\")\n}\n",
    ];
    for (i, case) in cases.iter().enumerate() {
        let path = dir.join(format!("case{i}.worm"));
        std::fs::write(&path, case).unwrap();
        let p = path.to_str().unwrap();
        let (code, out, _) = worm(&["check", p, "--json"]);
        assert_eq!(code, 1, "case {i} should fail first\n{out}");
        let grab = |key: &str| -> usize {
            let fix = &out[out.find("\"fix\":{").expect("fix present")..];
            let at = fix.find(key).unwrap() + key.len();
            fix[at..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap()
        };
        let (start, end) = (grab("\"start\":"), grab("\"end\":"));
        let fix = &out[out.find("\"fix\":{").unwrap()..];
        let r = fix.find("\"replacement\":\"").unwrap() + "\"replacement\":\"".len();
        let replacement = &fix[r..r + fix[r..].find('"').unwrap()];
        let fixed = format!("{}{}{}", &case[..start], replacement, &case[end..]);
        std::fs::write(&path, &fixed).unwrap();
        let (code, out, _) = worm(&["check", p, "--json"]);
        assert_eq!(code, 0, "case {i} after fix:\n{fixed}\n{out}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn outline_shows_headers_without_bodies() {
    let f = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/modules.worm");
    let (code, out, _) = worm(&["outline", f.to_str().unwrap()]);
    assert_eq!(code, 0);
    assert!(out.contains("fn centroid(points: List[Vec2]) -> Vec2    // line 4\n    requires len(points) > 0"), "{out}");
    assert!(out.contains("struct Vec2 { x: Float, y: Float }"), "{out}");
    assert!(out.contains("ensures result >= 0.0"), "{out}");
    assert!(!out.contains("sqrt("), "bodies must not appear:\n{out}");
}

#[test]
fn fix_applies_only_safe_fixes() {
    let dir = std::env::temp_dir().join(format!("worm-safe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.worm");
    // `let mut` and the missing effect are safe; the typo `totl` is a guess.
    let src = "fn f(total: Int) -> Int {\n    let mut n = totl\n    print(n)\n    n\n}\n";
    std::fs::write(&path, src).unwrap();
    let (code, _, _) = worm(&["fix", path.to_str().unwrap()]);
    assert_eq!(code, 1, "the typo must remain an error");
    let fixed = std::fs::read_to_string(&path).unwrap();
    assert_eq!(fixed, "fn f(total: Int) -> Int ! io {\n    var n = totl\n    print(n)\n    n\n}\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fmt_is_canonical_and_idempotent() {
    // Everything shipped is already in canonical form.
    for dir in ["examples", "tests/corpus", "tests/corpus/tiny"] {
        for f in worm_files(dir) {
            let (code, out, err) = worm(&["fmt", f.to_str().unwrap(), "--check"]);
            assert_eq!(code, 0, "{out}{err}");
        }
    }
    let dir = std::env::temp_dir().join(format!("worm-fmt-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.worm");
    let ugly = "fn f(a: Int,\n      b: Int) -> Int\nrequires a > 0\n{\n\n\n  let x = a +\n  b\n\t\tif x > 1 {\n x  // keep   this\n} else {\n   0 }\n}\n\n\n\ntest \"t\" { assert f(1, 2) == 3 }";
    std::fs::write(&path, ugly).unwrap();
    let p = path.to_str().unwrap();
    assert_eq!(worm(&["fmt", p, "--check"]).0, 1);
    assert_eq!(worm(&["fmt", p]).0, 0);
    let once = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        once,
        "fn f(a: Int,\n    b: Int) -> Int\n    requires a > 0\n{\n    let x = a +\n        b\n    if x > 1 {\n        x  // keep   this\n    } else {\n        0 }\n}\n\ntest \"t\" { assert f(1, 2) == 3 }\n"
    );
    assert_eq!(worm(&["fmt", p, "--check"]).0, 0, "formatting twice changes nothing");
    assert_eq!(worm(&["test", p]).0, 0, "the program still means the same");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sandbox_confines_files_and_steps() {
    let dir = std::env::temp_dir().join(format!("worm-jail-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("data")).unwrap();
    std::fs::write(dir.join("secret.txt"), "secret").unwrap();
    std::fs::write(dir.join("data/a.txt"), "hi").unwrap();
    let prog = dir.join("p.worm");
    std::fs::write(
        &prog,
        "fn main() ! io, fs, env {\n    match read_file(args()[0]) {\n        Ok(t) => print(t)\n        Err(e) => print(e)\n    }\n}\n",
    )
    .unwrap();
    let p = prog.to_str().unwrap();
    let grant = format!("io,env,fs:{}", dir.join("data").display());
    let inside = dir.join("data/a.txt");
    let (code, out, _) = worm(&["run", p, "--allow", &grant, "--", inside.to_str().unwrap()]);
    assert_eq!((code, out.trim()), (0, "hi"));
    for escape in ["secret.txt", "data/../secret.txt"] {
        let target = dir.join(escape);
        let (code, out, err) = worm(&["run", p, "--allow", &grant, "--", target.to_str().unwrap()]);
        assert_eq!(code, 1, "{out}{err}");
        assert!(err.contains("R0013") && !out.contains("secret"), "{out}{err}");
    }
    // Writing through a link that points nowhere would create its target.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("created.txt"), dir.join("data/dangling")).unwrap();
        let w = dir.join("w.worm");
        std::fs::write(&w, "fn main() ! io, fs, env {\n    print(write_file(args()[0], \"escaped\"))\n}\n").unwrap();
        let link = dir.join("data/dangling");
        let (code, _, err) = worm(&["run", w.to_str().unwrap(), "--allow", &grant, "--", link.to_str().unwrap()]);
        assert_eq!(code, 1, "{err}");
        assert!(err.contains("R0013") && !dir.join("created.txt").exists(), "{err}");
        // A missing directory inside the grant is an ordinary error value.
        let deep = dir.join("data/none/x.txt");
        let (code, out, err) = worm(&["run", w.to_str().unwrap(), "--allow", &grant, "--", deep.to_str().unwrap()]);
        assert_eq!(code, 0, "{err}");
        assert!(out.starts_with("Err("), "{out}");
    }
    // Every test has its own step budget.
    let t = dir.join("t.worm");
    std::fs::write(&t, "fn double(n: Int) -> Int { n * 2 }\ntest \"endless\" fails R0012 {\n    var i = 0\n    while i >= 0 { i += 1 }\n}\ntest \"small\" { assert double(1) == 2 }\n").unwrap();
    let (code, out, err) = worm(&["test", t.to_str().unwrap(), "--max-steps", "1000"]);
    assert_eq!(code, 0, "{out}{err}");
    let spin = dir.join("spin.worm");
    std::fs::write(&spin, "fn main() {\n    var i = 0\n    while i >= 0 { i += 1 }\n}\n").unwrap();
    let (code, _, err) = worm(&["run", spin.to_str().unwrap(), "--max-steps", "10000"]);
    assert_eq!(code, 1);
    assert!(err.contains("R0012"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn private_functions_stay_in_their_file() {
    let dir = std::env::temp_dir().join(format!("worm-priv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lib.worm"),
        "private fn helper(x: Int) -> Int { x + 1 }\nfn api(x: Int) -> Int { helper(x).helper() }\nfn pick() -> Fn(Int) -> Int { helper }\n",
    )
    .unwrap();
    let main = dir.join("main.worm");
    std::fs::write(
        &main,
        "import \"lib.worm\"\nprivate fn helper(s: Str) -> Str { s + \"!\" }\nfn main() ! io {\n    print(helper(\"b\"))\n    print(api(1))\n    print(map([\"x\"], fn(s) => s.helper()))\n    print(pick()(5))\n    print(pick())\n}\n",
    )
    .unwrap();
    let (code, out, err) = worm(&["run", main.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "b!\n3\n[\"x!\"]\n6\nfn helper\n");
    // Another file cannot reach it, and the message says why.
    let other = dir.join("other.worm");
    std::fs::write(&other, "import \"lib.worm\"\nfn main() ! io { print(helper(1)) }\n").unwrap();
    let (code, _, err) = worm(&["check", other.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(err.contains("E0203") && err.contains("`private` there"), "{err}");
    assert!(!err.contains('\u{1}'), "internal names must not leak: {err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn constants_are_shared_or_private_across_files() {
    let dir = std::env::temp_dir().join(format!("worm-const-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lib.worm"),
        "const limit: Int = 10\nprivate const step: Int = 2\nfn lib_steps() -> Int { limit / step }\n",
    )
    .unwrap();
    let main = dir.join("main.worm");
    std::fs::write(
        &main,
        "import \"lib.worm\"\nprivate const step: Int = 5\nfn main() ! io {\n    print(\"{limit} {step} {lib_steps()} {limit / step}\")\n}\n",
    )
    .unwrap();
    let (code, out, err) = worm(&["run", main.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "10 5 5 2\n");
    let (_, out, _) = worm(&["outline", dir.join("lib.worm").to_str().unwrap()]);
    assert!(out.contains("const limit: Int    // line 1") && out.contains("private const step: Int    // line 2"), "{out}");
    // `name()` on a constant is repaired by `worm fix`.
    let called = dir.join("called.worm");
    std::fs::write(&called, "const limit: Int = 10\nfn main() ! io {\n    print(limit())\n}\n").unwrap();
    let (_, _, _) = worm(&["fix", called.to_str().unwrap()]);
    assert_eq!(std::fs::read_to_string(&called).unwrap(), "const limit: Int = 10\nfn main() ! io {\n    print(limit)\n}\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn private_types_stay_in_their_file() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/private");
    let main = dir.join("main.worm");
    let (code, out, err) = worm(&["test", main.to_str().unwrap(), "--all"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("3 passed, 0 failed"), "{out}");
    // The same names mean different types in different files, and print plainly.
    let (code, out, err) = worm(&["run", main.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "Tip(7)\nTip(7) [Tip(7), Tip(7)] true\n1\n");
    let bad = dir.join("bad.worm");
    let (code, _, err) = worm(&["check", bad.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert_eq!(err.matches("`private` there").count(), 3, "{err}");
    assert!(err.contains("`Str` is a built-in name"), "{err}");
    assert!(!err.contains('\u{1}'), "internal names must not leak: {err}");
    for f in ["main.worm", "lib/a.worm", "lib/b.worm"] {
        let (code, _, err) = worm(&["fmt", "--check", dir.join(f).to_str().unwrap()]);
        assert_eq!(code, 0, "{f}: {err}");
    }
}

#[test]
fn copies_report_names_the_line_that_copied() {
    let dir = std::env::temp_dir().join(format!("worm-copies-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let slow = dir.join("slow.worm");
    std::fs::write(
        &slow,
        "fn main() ! io {\n    var m: Map[Int, List[Int]] = Map()\n    for i in range(0, 100) {\n        let cur = unwrap_or(get(m, 0), [])\n        m = insert(m, 0, push(cur, i))\n    }\n    print(len(m[0]))\n}\n",
    )
    .unwrap();
    let (code, out, err) = worm(&["run", slow.to_str().unwrap(), "--copies"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "100\n");
    assert!(err.contains("copies: 4950 element(s) copied in 1 place(s)"), "{err}");
    assert!(err.contains("slow.worm:5:26") && err.contains("m = insert(m, 0, push(cur, i))"), "{err}");
    // The same work written with `update` copies nothing.
    let fast = dir.join("fast.worm");
    std::fs::write(
        &fast,
        "fn main() ! io {\n    var m: Map[Int, List[Int]] = Map()\n    for i in range(0, 100) {\n        m = update(m, 0, [], fn(cur) => push(cur, i))\n    }\n    print(len(m[0]))\n}\n",
    )
    .unwrap();
    let (code, out, err) = worm(&["run", fast.to_str().unwrap(), "--copies"]);
    assert_eq!((code, out.as_str()), (0, "100\n"), "{err}");
    assert!(err.contains("copies: no shared list or map was copied"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fix_adds_an_effect_after_an_unfixable_effect_variable() {
    let dir = std::env::temp_dir().join(format!("worm-fixev-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("f.worm");
    std::fs::write(
        &f,
        "fn loud(x: Int) -> Int ! io {\n    print(x)\n    x\n}\nfn quiet(x: Int) -> Int { x }\nfn hof(k: Fn(Fn(Int) -> Int ! e) -> Int ! e) -> Int ! e { k(quiet) }\nfn main() {\n    let _ = hof(fn(f) => f(1) + loud(2))\n}\n",
    )
    .unwrap();
    let _ = worm(&["fix", f.to_str().unwrap()]);
    let text = std::fs::read_to_string(&f).unwrap();
    assert!(text.contains("fn main() ! io {"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn allow_restricts_effects() {
    let hello = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/hello.worm");
    let p = hello.to_str().unwrap();
    let (code, _, err) = worm(&["run", p, "--allow", "none"]);
    assert_eq!(code, 1);
    assert!(err.contains("E0303"), "{err}");
    let (code, out, _) = worm(&["run", p, "--allow", "io"]);
    assert_eq!(code, 0);
    assert_eq!(out, "Hello, world!\n");
}
