//! Interpreter behaviour test262 doesn't cover: garbage collection, termination of runaway
//! scripts, and recursion limits that hold on an ordinary 8 MB thread.

use bb_js::{Value, Vm};

fn run(src: &str) -> (Vm, Result<Value, Value>) {
    let mut vm = Vm::new();
    let r = vm.run_script(src);
    (vm, r)
}

fn number(src: &str) -> f64 {
    match run(src).1 {
        Ok(Value::Number(n)) => n,
        Ok(v) => panic!("{src}: not a number: {v:?}"),
        Err(e) => {
            let mut vm = Vm::new();
            panic!("{src}: threw {}", vm.describe(&e))
        }
    }
}

#[test]
fn garbage_is_collected() {
    let (vm, r) = run("var keep = []; for (var i = 0; i < 300000; i++) { var o = {i: i, next: {i: i}}; if (i % 1000 == 0) keep.push(o) } keep.length");
    assert!(matches!(r, Ok(Value::Number(n)) if n == 300.0));
    // 600 000 objects were made; the live ones are the realm, `keep` and its 300 entries.
    assert!(vm.heap.live_objects() < 100_000, "{} objects still live", vm.heap.live_objects());
}

#[test]
fn closures_survive_collection() {
    let n = number(
        "function counter() { var c = 0; return function () { return ++c } }
         var f = counter();
         for (var i = 0; i < 400000; i++) { [i, {i}]; f() }
         f()",
    );
    assert_eq!(n, 400001.0);
}

#[test]
fn fuel_terminates_infinite_loops_even_inside_try() {
    for src in [
        "while (true) {}",
        "for (;;) { try { while (true) {} } catch (e) {} finally { continue } }",
        "function f() { try { f() } finally { f() } } f()",
    ] {
        let mut vm = Vm::new();
        vm.fuel = Some(2_000_000);
        let r = vm.run_script(src);
        assert!(r.is_err() && vm.terminated, "{src}");
    }
}

#[test]
fn fuel_reaches_natives_looping_over_huge_array_likes() {
    let mut vm = Vm::new();
    vm.fuel = Some(1_000_000);
    let r = vm.run_script("Array.prototype.indexOf.call({length: 2 ** 53 - 1}, 1)");
    assert!(r.is_err() && vm.terminated);
}

#[test]
fn deep_recursion_is_a_range_error_on_a_normal_stack() {
    let srcs = [
        "function f() { return f() } f()",
        "({ get x() { return this.x } }).x",
        "var o = {}; o.toString = function () { return String(o) }; String(o)",
        "var a = []; a[0] = a; String(a)",
        "function g() { return [0].map(g) } g()",
    ];
    // An 8 MB stack, the usual main-thread default.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            for src in srcs {
                let (mut vm, r) = run(src);
                let e = r.expect_err(src);
                assert!(vm.describe(&e).starts_with("RangeError"), "{src}: {}", vm.describe(&e));
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn completion_values() {
    let (_, r) = run("1; if (true) {}");
    assert!(matches!(r, Ok(Value::Undefined)));
    assert_eq!(number("2; var x = 3;"), 2.0);
    assert_eq!(number("eval('4; {}')"), 4.0);
    assert_eq!(number("var s = 0; for (var i = 0; i < 4; i++) s += i"), 6.0);
}

#[test]
fn syntax_errors_and_uncaught_exceptions_reach_the_host() {
    let (mut vm, r) = run("var = 1");
    let e = r.unwrap_err();
    assert!(vm.describe(&e).starts_with("SyntaxError"));
    let (mut vm, r) = run("throw new TypeError('nope')");
    assert_eq!(vm.describe(&r.unwrap_err()), "TypeError: nope");
}

#[test]
fn binary_operator_precedence() {
    assert_eq!(number("1 + 2 * 3"), 7.0);
    assert_eq!(number("10 - 6 / 2"), 7.0);
    assert_eq!(number("var a = 2019, b = 5; a - b * 400"), 19.0);
    assert_eq!(number("1 + 2 % 2"), 1.0);
    assert_eq!(number("2 ** 3 ** 2"), 512.0);
    assert_eq!(number("10 - 2 - 3"), 5.0);
    assert_eq!(number("1 << 2 + 1"), 8.0);
    assert_eq!(number("1 | 2 & 3 ^ 4 === 4 ? 1 : 0"), 1.0);
}

#[test]
fn strict_tail_calls_run_in_constant_frames() {
    // §15.10: a million tail-recursive calls (an 8 MB thread would overflow without it).
    assert_eq!(
        number("'use strict'; function s(n, a) { return n === 0 ? a : s(n - 1, a + 1) } s(1000000, 0)"),
        1e6
    );
    // A call inside `try` is no tail call: the handler still catches.
    assert_eq!(
        number("'use strict'; function g() { throw 2 } function f() { try { return g() } catch (e) { return e } } f()"),
        2.0
    );
    // Sloppy code has no tail calls.
    assert!(run("function s(n) { return n === 0 ? 0 : s(n - 1) } s(1e6)").1.is_err());
}

#[test]
fn legacy_regexp_statics_keep_the_last_match() {
    let src = r#"
        /(b)(x)?(c)/.exec('aabcdd');
        var a = [RegExp.input, RegExp.lastMatch, RegExp.lastParen, RegExp.leftContext, RegExp.rightContext,
                 RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$4].join('|');
        RegExp.input = 'other';
        a + '/' + RegExp.$_ + '|' + RegExp['$`'] + '|' + RegExp["$'"]
    "#;
    let mut vm = Vm::new();
    let v = vm.run_script(src).expect("runs");
    let Value::String(s) = v else { panic!("a string") };
    assert_eq!(bb_js::vm::to_rust(&s), "aabcdd|bc|c|aa|dd|b||c|/other|aa|dd");
}

#[test]
fn a_global_replace_over_a_long_string_is_linear() {
    // 200,000 matches in a 400,000-character string: keeping both contexts of every match
    // copied 80 GB.
    let mut vm = Vm::new();
    let started = std::time::Instant::now();
    let v = vm.run_script("'ab'.repeat(200000).replace(/a/g, 'c').length").expect("runs");
    assert!(matches!(v, Value::Number(n) if n == 400000.0));
    assert!(started.elapsed().as_secs() < 20, "took {:?}", started.elapsed());
}
