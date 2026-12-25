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

/// What a script's string value is.
fn string(src: &str) -> String {
    match Vm::new().run_script(src) {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{src}: {other:?}"),
    }
}

#[test]
fn replace_without_result_arrays_gives_the_same_strings() {
    for (src, want) in [
        ("'a1b22'.replace(/\\d+/g, m => '<' + m + '>')", "a<1>b<22>"),
        ("'a1b22'.replace(/(\\w)(\\d)?/g, (m, a, b, i) => `${a}${b}${i}|`)", "a10|b22|2undefined4|"),
        ("'abc'.replace(/b/, '[$&$`$\\'$$]')", "a[bac$]c"),
        ("'abc'.replace(/(?:)/g, '-')", "-a-b-c-"),
        ("'x\\u{1F600}y'.replace(/(?:)/gu, '-')", "-x-\u{1F600}-y-"),
        ("'x\\u{1F600}y'.replace(/[^x]/gu, '.')", "x.."),
        ("'x\\u{1F600}y'.replace(/[^x]/g, '.')", "x..."),
        ("'aAbB'.replace(/B/gi, '')", "aA"),
        ("'one\\ntwo'.replace(/^/gm, '> ')", "> one\n> two"),
        ("'2020-12'.replace(/(?<y>\\d+)-(?<m>\\d+)/, '$<m>/$<y>')", "12/2020"),
        ("'aab'.replace(/a/y, 'x') + 'baa'.replace(/a/gy, 'x')", "xabbaa"),
        ("'none'.replace(/z/g, 'x')", "none"),
    ] {
        assert_eq!(string(src), want, "{src}");
    }
}

#[test]
fn replace_still_shows_script_every_step_it_can_observe() {
    for (src, want) in [
        // An own or inherited `exec`, `flags` or flag accessor of the page's is used.
        ("var r = /a/g; r.exec = () => null; 'aa'.replace(r, 'b')", "aa"),
        ("RegExp.prototype.exec = () => null; 'aa'.replace(/a/g, 'b')", "aa"),
        ("var r = /a/g; Object.defineProperty(r, 'flags', {value: ''}); 'aa'.replace(r, 'b')", "ba"),
        (
            "Object.defineProperty(RegExp.prototype, 'global', {get: () => false}); 'aa'.replace(/a/g, 'b')",
            "ba",
        ),
        (
            "delete RegExp.prototype.unicode; var n = 0; \
             Object.defineProperty(RegExp.prototype, 'unicode', {get() { n++; }}); \
             'aa'.replace(/a/g, 'b') + n",
            "bb1",
        ),
        // Also when the replacement's conversion to a string is what changes it.
        ("var r = /a/g; 'aa'.replace(r, {toString() { r.exec = () => null; return 'b'; }})", "aa"),
        ("class R extends RegExp { exec() { return null; } } 'aa'.replace(new R('a', 'g'), 'b')", "aa"),
        // `lastIndex` is reset by a global RegExp only, and a read-only one throws.
        (
            "var g = /a/g, r = /a/; g.lastIndex = r.lastIndex = 1; \
             'aa'.replace(g, 'b') + 'aa'.replace(r, 'b') + g.lastIndex + r.lastIndex",
            "bbba01",
        ),
        (
            "var r = Object.freeze(/a/g), e; try { 'aa'.replace(r, 'b') } catch (x) { e = x } \
             String(e instanceof TypeError)",
            "true",
        ),
        ("'x-y'.replace(/(-)(y)/g, ''); RegExp['$`'] + RegExp.$1 + RegExp.$2 + RegExp.lastMatch", "x-y-y"),
    ] {
        assert_eq!(string(src), want, "{src}");
    }
}

#[test]
fn split_by_search_gives_the_same_pieces() {
    for (src, want) in [
        ("'a1b22c'.split(/\\d/)", "[\"a\",\"b\",\"\",\"c\"]"),
        ("'abc'.split(/(?:)/)", "[\"a\",\"b\",\"c\"]"),
        ("'a-b-c'.split(/(-)(x)?/)", "[\"a\",\"-\",null,\"b\",\"-\",null,\"c\"]"),
        ("'a-b-c'.split(/(-)(x)?/, 3)", "[\"a\",\"-\",null]"),
        ("'a-b-c'.split(/-/, 1)", "[\"a\"]"),
        ("'-a-'.split(/-/)", "[\"\",\"a\",\"\"]"),
        ("'test'.split(/(?:)/, 2)", "[\"t\",\"e\"]"),
        ("'ab'.split(/a*?/)", "[\"a\",\"b\"]"),
        ("'ab'.split(/a*/)", "[\"\",\"b\"]"),
        ("'abc'.split(/$/)", "[\"abc\"]"),
        ("'a,b'.split(/,/y)", "[\"a\",\"b\"]"),
        ("'x\\u{1F600}y'.split(/(?:)/u).length + 0", "3"),
        ("RegExp.prototype.exec = () => null; 'a,b'.split(/,/)", "[\"a,b\"]"),
        ("'a,b;c'.split(/[,;]/); RegExp.rightContext", "\"c\""),
    ] {
        assert_eq!(string(&format!("var v = eval({src:?}); JSON.stringify(v)")), want, "{src}");
    }
}

#[test]
fn json_stringify_writes_members_in_place() {
    for (src, want) in [
        (
            "JSON.stringify({a: undefined, b: 1, c: () => 1, d: [undefined, null]})",
            "{\"b\":1,\"d\":[null,null]}",
        ),
        ("JSON.stringify({a: undefined})", "{}"),
        ("JSON.stringify({a: undefined}, null, 1)", "{}"),
        (
            "JSON.stringify([[], {}, [1, {x: 2}]], null, 1)",
            "[\n [],\n {},\n [\n  1,\n  {\n   \"x\": 2\n  }\n ]\n]",
        ),
        ("JSON.stringify(new Uint8Array([1, 255]))", "{\"0\":1,\"1\":255}"),
        (
            "JSON.stringify(new Float64Array([0.5, NaN, -0]), null, '-')",
            "{\n-\"0\": 0.5,\n-\"1\": null,\n-\"2\": 0\n}",
        ),
        ("JSON.stringify(Object.assign(new Uint8Array(1), {x: 'y'}))", "{\"0\":0,\"x\":\"y\"}"),
        ("JSON.stringify(new Uint8Array([1, 2]), (k, v) => k === '0' ? undefined : v)", "{\"1\":2}"),
        ("JSON.stringify(new Uint8Array([1, 2]), ['1'])", "{\"1\":2}"),
        ("Uint8Array.prototype.toJSON = () => 'mine'; JSON.stringify([new Uint8Array(1)])", "[\"mine\"]"),
        (
            "JSON.stringify([9007199254740991, 9007199254740993, 1e21, 123456789012, -7, 0.1])",
            "[9007199254740991,9007199254740992,1e+21,123456789012,-7,0.1]",
        ),
        ("String(JSON.stringify(undefined))", "undefined"),
    ] {
        assert_eq!(string(src), want, "{src}");
    }
}

#[test]
fn numbers_to_int32_and_typed_array_elements() {
    for (src, want) in [
        ("[2**31, -(2**31) - 1, 2**32 + 5, -1.9, 2**53 + 2, 2**63, 2**64 + 2**12, -(2**70), NaN, Infinity].map(x => x | 0)",
         "[-2147483648,2147483647,5,-1,2,0,4096,0,0,0]"),
        ("var a = new Uint8Array(3); a[0] = 257; a[1] = '7'; a[3] = 1; a[-1] = 1; [a[0], a[1], a[2], a[3], a.length]",
         "[1,7,0,null,3]"),
        ("[...new Uint8ClampedArray([300, -5, 1.5, 2.5, NaN])]", "[255,0,2,2,0]"),
        ("var b = new ArrayBuffer(8), v = new DataView(b); v.setInt16(0, -2); v.setFloat32(4, 1.5, true); \
          [v.getUint8(0), v.getUint8(1), v.getInt16(0), v.getFloat32(4, true), new Float32Array(b)[1]]",
         "[255,254,-2,1.5,1.5]"),
        ("var a = new Uint8Array(1), t = 0; try { 'use strict'; a[0] = {valueOf() { throw 7; }} } catch (e) { t = e } [t, a[0]]",
         "[7,0]"),
    ] {
        assert_eq!(string(&format!("JSON.stringify((() => eval({src:?}))())")), want, "{src}");
    }
}
