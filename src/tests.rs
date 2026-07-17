//! Unit tests for the ChillJinn core.
use crate::db::TrieDB;
use crate::index::{self, ProjectIndex};
use crate::{context, diag, lang};
use std::collections::HashMap;
use std::path::Path;

#[test]
fn trailing_ident_extracts_word() {
    assert_eq!(context::trailing_ident("let x = foo"), "foo");
    assert_eq!(context::trailing_ident("a.b.c"), "c");
    assert_eq!(context::trailing_ident("two_sum"), "two_sum");
    assert_eq!(context::trailing_ident("x + "), "");
}

#[test]
fn completion_grammar_restricts_to_known() {
    let proj = ProjectIndex::load(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").as_path());
    // "Mod" -> "el" (suffix of Model) with its real methods as `::` members.
    let g = proj.completion_grammar("Mod", 40, "rust").expect("Model matches Mod");
    assert!(g.starts_with("root ::= "));
    assert!(g.contains("\"el\""));
    assert!(g.contains("\"::\"") && (g.contains("\"load\"") || g.contains("\"complete\"")), "{g}");
    // tail can't start with ':' -> invented `::default` is unreachable.
    assert!(g.contains("[^:\\r\\n]"));
    assert!(proj.completion_grammar("Zzqx", 40, "rust").is_none());
    assert!(proj.completion_grammar("", 40, "rust").is_none());
}

#[test]
fn grammar_separator_is_language_specific() {
    let idx = ProjectIndex::from_local(HashMap::from([
        ("Dog".to_string(), "class Dog".to_string()),
        ("Dog::bark".to_string(), "def bark(self)".to_string()),
    ]));
    // python -> `.` member access
    let py = idx.completion_grammar("Do", 40, "python").unwrap();
    assert!(py.contains("\".\"") && py.contains("\"bark\""), "{py}");
    assert!(py.contains("[^.\\r\\n]"), "{py}"); // tail guard uses '.'
    // rust -> `::`
    let rs = idx.completion_grammar("Do", 40, "rust").unwrap();
    assert!(rs.contains("\"::\""), "{rs}");
}

#[test]
fn is_reference_distinguishes_binding_from_use() {
    assert!(!context::is_reference("let m"));        // new binding
    assert!(!context::is_reference("    let mut m")); // new binding
    assert!(!context::is_reference("fn two"));        // new fn name
    assert!(context::is_reference("let x = M"));      // reference (RHS)
    assert!(context::is_reference("foo(Ba"));         // reference (arg)
}

#[test]
fn context_prefix_feeds_typed_def() {
    // A project def `Model` should be injected while typing `M`.
    let db = TrieDB::new(":memory:").unwrap();
    let proj = ProjectIndex::load(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").as_path());
    let ctx = context::build(&db, &proj, "rust", "1.92", "let m = M").unwrap();
    assert!(ctx.contains("Model"), "typing M should feed the Model sig: {ctx}");
}

#[test]
fn is_reference_edge_positions() {
    // reference (should complete existing symbols)
    assert!(context::is_reference("obj.meth"));       // method access
    assert!(context::is_reference("let x: Ve"));      // type annotation
    assert!(context::is_reference("fn f(x: i3"));     // param type
    assert!(context::is_reference("use std::co"));    // path
    assert!(context::is_reference("a + b"));          // after operator
    assert!(context::is_reference("foo::Ba"));        // path segment
    // binding (introducing a NEW name -> no grammar/prefix)
    assert!(!context::is_reference("pub fn ba"));
    assert!(!context::is_reference("let mut co"));
    assert!(!context::is_reference("struct Fo"));
    assert!(!context::is_reference("const MA"));
}

#[test]
fn trailing_ident_edge() {
    assert_eq!(context::trailing_ident("a::b"), "b");
    assert_eq!(context::trailing_ident("a.b.c"), "c");
    assert_eq!(context::trailing_ident("foo()"), "");
    assert_eq!(context::trailing_ident("x1_y2"), "x1_y2");
    assert_eq!(context::trailing_ident(""), "");
    assert_eq!(context::trailing_ident("   "), "");
}

#[test]
fn context_tier_order_stdlib_before_user() {
    let db = TrieDB::new(":memory:").unwrap();
    db.insert_api_sig("rust", "1.92", "Astd", "fn astd()", "").unwrap();
    let proj = ProjectIndex::from_local(HashMap::from([
        ("Buser".to_string(), "fn buser()".to_string()),
    ]));
    let ctx = context::build(&db, &proj, "rust", "1.92", "Astd Buser").unwrap();
    let a = ctx.find("fn astd()").unwrap();
    let b = ctx.find("fn buser()").unwrap();
    assert!(a < b, "stdlib should come before user defs: {ctx}");
}

#[test]
fn index_edge_rust_signatures() {
    let src = "pub(crate) async fn foo<T>(x: T) -> T { x }\n";
    let d = index::parse_defs("rust", src);
    assert_eq!(d[0].0, "foo");
    assert!(d[0].1.contains("fn foo<T>"), "{}", d[0].1);
}

#[test]
fn context_dedups_sig_lines() {
    // Same signature from stdlib (api_sigs) and user (index) -> appears once.
    let db = TrieDB::new(":memory:").unwrap();
    db.insert_api_sig("rust", "1.92", "foobar", "pub fn foobar()", "").unwrap();
    let proj = ProjectIndex::from_local(HashMap::from([
        ("foobar".to_string(), "pub fn foobar()".to_string()),
    ]));
    let ctx = context::build(&db, &proj, "rust", "1.92", "foobar(").unwrap();
    assert_eq!(ctx.matches("pub fn foobar()").count(), 1, "{ctx}");
}

#[test]
fn context_drops_useless_entries() {
    let db = TrieDB::new(":memory:").unwrap();
    db.insert_api_sig("rust", "1.92", "widget", "pub fn widget()", "").unwrap();
    db.insert_api_sig("rust", "1.92", "mymod", "mod mymod;", "").unwrap();
    db.insert_api_sig("rust", "1.92", "myimpl", "impl Foo", "").unwrap();
    let proj = ProjectIndex::load(std::path::Path::new("/nonexistent"));
    let ctx = context::build(&db, &proj, "rust", "1.92", "widget mymod myimpl").unwrap();
    assert!(ctx.contains("pub fn widget()"), "{ctx}");
    assert!(!ctx.contains("mod mymod"), "{ctx}");
    assert!(!ctx.contains("impl Foo"), "{ctx}");
}

#[test]
fn context_injects_learned_instructions() {
    let db = TrieDB::new(":memory:").unwrap();
    db.insert_instruction("prefer early returns").unwrap();
    let proj = ProjectIndex::load(Path::new("/nonexistent")); // no sigs
    // Style rules injected even when nothing else matches.
    let ctx = context::build(&db, &proj, "rust", "1.92", "let x = 1;").unwrap();
    assert!(ctx.contains("// style: prefer early returns"), "{ctx}");
    // Python uses the '#' comment prefix.
    let py = context::build(&db, &proj, "python", "3.12", "x = 1").unwrap();
    assert!(py.contains("# style: prefer early returns"), "{py}");
}

#[test]
fn instructions_dedup_and_clear() {
    let db = TrieDB::new(":memory:").unwrap();
    db.insert_instruction("rule a").unwrap();
    db.insert_instruction("rule a").unwrap(); // UNIQUE -> ignored
    db.insert_instruction("rule b").unwrap();
    assert_eq!(db.instructions().unwrap(), vec!["rule a", "rule b"]);
    db.clear_examples().unwrap(); // examples clear independently of instructions
    assert_eq!(db.instructions().unwrap().len(), 2);
}

#[test]
fn top_level_texts_splits_items() {
    let src = "fn a() {}\nstruct B { x: i32 }\nfn c() -> i32 { 0 }\n";
    let items = index::top_level_texts("rust", src).unwrap();
    assert_eq!(items.len(), 3);
    assert!(items[0].contains("fn a"));
    assert!(items[1].contains("struct B"));
    // unknown language -> no grammar -> None
    assert!(index::top_level_texts("brainfuck", src).is_none());
}

#[test]
fn detects_rust_from_cargo() {
    let (l, v) = lang::detect(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("detect");
    assert_eq!(l, "rust");
    assert!(!v.is_empty());
}

#[test]
fn context_injects_matching_sig() {
    let db = TrieDB::new(":memory:").unwrap();
    db.insert_api_sig("rust", "1.92", "HashMap", "pub fn insert(&mut self, k: K, v: V) -> Option<V>", "insert a key/value").unwrap();
    let proj = ProjectIndex::load(Path::new("/nonexistent")); // empty
    let ctx = context::build(&db, &proj, "rust", "1.92", "let m = HashMap::new();").unwrap();
    assert!(ctx.contains("insert(&mut self"));
    assert!(ctx.starts_with("// available rust 1.92 API"));
    assert!(context::build(&db, &proj, "rust", "1.92", "let x = 1;").unwrap().is_empty());
}

#[test]
fn index_extracts_rust_sig_and_doc() {
    let src = "/// adds one\npub fn bar(n: i32) -> i32 { n + 1 }\n";
    let d = index::parse_defs("rust", src);
    assert_eq!(d[0], ("bar".into(), "pub fn bar(n: i32) -> i32".into(), "adds one".into()));
}

#[test]
fn index_extracts_python() {
    let src = "# greets\ndef hello(name):\n    return name\n\nclass Dog:\n    def bark(self):\n        pass\n";
    let map: HashMap<_, _> = index::parse_defs("python", src).into_iter().map(|(n, s, d)| (n, (s, d))).collect();
    assert_eq!(map.get("hello").unwrap(), &("def hello(name)".to_string(), "greets".to_string()));
    assert!(map.contains_key("Dog"));
    // class method indexed as canonical `Class::method`
    assert_eq!(map.get("Dog::bark").unwrap().0, "def bark(self)");
}

#[test]
fn index_scans_this_crate() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let idx = ProjectIndex::load(&src);
    assert!(idx.len() > 0);
    assert!(idx.get(&["parse_defs".to_string()]).iter().any(|s| s.contains("fn parse_defs")));
}

#[test]
fn diag_parses_cargo_format() {
    let mut db = TrieDB::new(":memory:").unwrap();
    let stderr = "\
error[E0308]: mismatched types
  --> src/main.rs:10:5
   |
error: expected one of `,`
  --> src/main.rs:12:1";
    assert_eq!(diag::record(&mut db, "c", stderr).unwrap(), 2); // "c" -> no rustc call
    assert_eq!(db.error_at("src/main.rs", 10).unwrap(), Some(("E0308".into(), "mismatched types".into())));
    assert_eq!(db.error_at("src/main.rs", 12).unwrap(), Some(("".into(), "expected one of `,`".into())));
    assert!(db.error_at("src/main.rs", 99).unwrap().is_none());
}

#[test]
fn diag_parses_python_traceback() {
    let mut db = TrieDB::new(":memory:").unwrap();
    // SyntaxError (single frame)
    let syntax = "  File \"/home/a/tst.py\", line 2\n    print(\"YO!)\n          ^\nSyntaxError: unterminated string literal (detected at line 2)";
    assert_eq!(diag::record(&mut db, "python", syntax).unwrap(), 1);
    assert_eq!(
        db.error_at("/home/a/tst.py", 2).unwrap(),
        Some(("SyntaxError".into(), "unterminated string literal (detected at line 2)".into()))
    );
    // Runtime traceback (deepest frame wins)
    let mut db = TrieDB::new(":memory:").unwrap();
    let tb = "Traceback (most recent call last):\n  File \"app.py\", line 3, in <module>\n    f()\n  File \"app.py\", line 1, in f\n    return 1/0\nZeroDivisionError: division by zero";
    assert_eq!(diag::record(&mut db, "python", tb).unwrap(), 1);
    assert_eq!(db.error_at("app.py", 1).unwrap(), Some(("ZeroDivisionError".into(), "division by zero".into())));
}

#[test]
fn diag_parses_gdb_backtrace() {
    let mut db = TrieDB::new(":memory:").unwrap();
    // First frames are std (skipped); first user frame is the crash site.
    let out = "Program received signal SIGSEGV, Segmentation fault.\n\
0x0000555 in core::ptr::foo () at /rustc/abc/library/core/src/ptr.rs:100\n\
#0  0x0000555 in core::ptr::foo () at /rustc/abc/library/core/src/ptr.rs:100\n\
#1  0x0000556 in myapp::run (x=5) at src/main.rs:42";
    assert_eq!(diag::record(&mut db, "rust", out).unwrap(), 1);
    assert_eq!(db.error_at("src/main.rs", 42).unwrap(), Some(("SIGSEGV".into(), "Segmentation fault".into())));
}

#[test]
fn diag_parses_msvc_format() {
    let mut db = TrieDB::new(":memory:").unwrap();
    let stderr = "\
app.ts(3,5): error TS1005: ';' expected.
main.cpp(10): error C2143: syntax error";
    assert_eq!(diag::record(&mut db, "c", stderr).unwrap(), 2);
    assert_eq!(db.error_at("app.ts", 3).unwrap(), Some(("TS1005".into(), "';' expected.".into())));
    assert_eq!(db.error_at("main.cpp", 10).unwrap(), Some(("C2143".into(), "syntax error".into())));
}

#[test]
fn diag_parses_gnu_format() {
    let mut db = TrieDB::new(":memory:").unwrap();
    let stderr = "\
main.c:8:5: error: expected ';' before 'return'
foo.cpp:3: fatal error: no such file
main.c: In function 'main':";
    assert_eq!(diag::record(&mut db, "c", stderr).unwrap(), 2);
    assert_eq!(db.error_at("main.c", 8).unwrap(), Some(("".into(), "expected ';' before 'return'".into())));
    assert_eq!(db.error_at("foo.cpp", 3).unwrap(), Some(("".into(), "no such file".into())));
}
