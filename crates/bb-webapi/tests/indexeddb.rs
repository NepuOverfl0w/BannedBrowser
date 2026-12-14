//! Indexed Database 3.0: opening and upgrading, object stores with in-line and out-of-line
//! keys and key generators, indexes (unique and multiEntry), cursors in each direction,
//! transaction lifetimes (auto-commit, abort, inactive after the task), version changes
//! between connections, key comparison and key ranges.
//!
//! The databases live in one process-wide world, so each test uses its own names.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Page;

impl Embedder for Page {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("no scripts".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
}

fn run_at(url: &str, src: &str) -> String {
    let mut w = Window::new(Url::parse(url).unwrap(), Rc::new(Page));
    w.load_html("<!doctype html><body>");
    w.run_script(&format!(
        "var log = []; function t(f) {{ try {{ f(); log.push('ok'); }} catch (e) {{ log.push(e.name); }} }}\n{src}"
    ));
    for _ in 0..50 {
        w.run_tasks();
    }
    match w.vm.run_script("log.join('|')") {
        Ok(Value::String(s)) => bb_js::vm::to_rust(&s),
        other => panic!("{other:?}"),
    }
}

fn run(src: &str) -> String {
    run_at("https://example.test/", src)
}

#[test]
fn open_upgrade_and_store_records() {
    let got = run("var r = indexedDB.open('basic', 2);\
         log.push(r instanceof IDBOpenDBRequest, r.readyState);\
         t(() => r.result);\
         r.onupgradeneeded = e => {\
           var db = r.result;\
           log.push('upgrade', e.oldVersion, e.newVersion, r.transaction.mode);\
           var s = db.createObjectStore('people', {keyPath: 'id'});\
           var g = db.createObjectStore('gen', {autoIncrement: true});\
           s.createIndex('byName', 'name');\
           s.put({id: 2, name: 'b'}); s.add({id: 1, name: 'a'});\
           g.add('x'); g.add('y'); g.put('z', 10); g.add('w');\
           log.push(Array.from(db.objectStoreNames).join(','));\
         };\
         r.onsuccess = () => {\
           var db = r.result;\
           log.push('success', db.name, db.version);\
           var tx = db.transaction(['people', 'gen']);\
           var s = tx.objectStore('people');\
           log.push(s === tx.objectStore('people'), s.keyPath, s.autoIncrement);\
           s.get(1).onsuccess = e => log.push('get', e.target.result.name);\
           s.getAll().onsuccess = e => log.push('all', e.target.result.map(x => x.id).join(','));\
           s.index('byName').getKey('b').onsuccess = e => log.push('byName', e.target.result);\
           tx.objectStore('gen').getAllKeys().onsuccess = e => log.push('keys', e.target.result.join(','));\
           s.count().onsuccess = e => log.push('count', e.target.result);\
           tx.oncomplete = () => log.push('complete');\
         };");
    assert_eq!(
        got,
        "true|pending|InvalidStateError|upgrade|0|2|versionchange|gen,people|success|basic|2|true|id|false|\
         get|a|all|1,2|byName|2|keys|1,2,10,11|count|2|complete"
    );
}

#[test]
fn write_rules_and_errors() {
    let got = run("var r = indexedDB.open('errors');\
         r.onupgradeneeded = () => {\
           var db = r.result;\
           var s = db.createObjectStore('s', {keyPath: 'k'});\
           var o = db.createObjectStore('o');\
           t(() => db.createObjectStore('s'));\
           t(() => db.createObjectStore('bad', {keyPath: 'a b'}));\
           t(() => db.createObjectStore('bad', {keyPath: '', autoIncrement: true}));\
           t(() => s.put({k: 1}, 1));\
           t(() => s.put({nokey: 1}));\
           t(() => o.put('v'));\
           t(() => o.put('v', {}));\
           t(() => o.put(function () {}, 1));\
           s.createIndex('u', 'u', {unique: true});\
           s.put({k: 1, u: 'same'});\
           s.add({k: 1}).onerror = e => { log.push('add', e.target.error.name); e.preventDefault(); };\
           s.put({k: 2, u: 'same'}).onerror = e => { log.push('unique', e.target.error.name); e.preventDefault(); };\
         };\
         r.onsuccess = () => {\
           var db = r.result;\
           var tx = db.transaction('s');\
           t(() => tx.objectStore('s').put({k: 3}));\
           t(() => db.transaction('missing'));\
           t(() => db.transaction([]));\
           t(() => db.transaction('s', 'bogus'));\
           t(() => db.createObjectStore('x'));\
           var st = tx.objectStore('s');\
           setTimeout(() => t(() => st.get(1)), 0);\
         };");
    assert_eq!(
        got,
        "ConstraintError|SyntaxError|InvalidAccessError|DataError|DataError|DataError|DataError|\
         DataCloneError|add|ConstraintError|unique|ConstraintError|\
         ReadOnlyError|NotFoundError|InvalidAccessError|TypeError|InvalidStateError|TransactionInactiveError"
    );
}

#[test]
fn cursors_in_each_direction() {
    let got = run("var r = indexedDB.open('cursors');\
         r.onupgradeneeded = () => {\
           var s = r.result.createObjectStore('s');\
           s.createIndex('tag', 'tag');\
           s.createIndex('tags', 'tags', {multiEntry: true});\
           s.put({tag: 'a', tags: ['x', 'y']}, 1); s.put({tag: 'b', tags: ['y']}, 2);\
           s.put({tag: 'a', tags: []}, 3); s.put({tag: 'c', tags: ['x', 'x']}, 4);\
         };\
         function walk(src, query, dir, label, done) {\
           var out = [];\
           var req = src.openCursor(query, dir);\
           req.onsuccess = () => {\
             var c = req.result;\
             if (!c) { log.push(label + ':' + out.join(',')); if (done) done(); return; }\
             out.push(c.key + '/' + c.primaryKey);\
             c.continue();\
           };\
         }\
         r.onsuccess = () => {\
           var tx = r.result.transaction('s', 'readwrite');\
           var s = tx.objectStore('s');\
           walk(s, null, 'next', 'next');\
           walk(s, IDBKeyRange.bound(2, 4, false, true), 'prev', 'prev');\
           walk(s.index('tag'), null, 'nextunique', 'nextunique');\
           walk(s.index('tag'), null, 'prevunique', 'prevunique');\
           walk(s.index('tags'), null, 'next', 'multi');\
           var adv = s.openCursor();\
           var n = 0;\
           adv.onsuccess = () => {\
             var c = adv.result;\
             if (!c) return;\
             n++;\
             if (c.key === 1) { t(() => c.advance(0)); c.advance(2); } else { t(() => c.continue(1)); c.update({tag: 'z', tags: []}).onsuccess = e => log.push('updated', e.target.result); }\
           };\
           var pk = s.index('tag').openKeyCursor(null, 'next');\
           var once = false;\
           pk.onsuccess = () => {\
             var c = pk.result;\
             if (!c) return log.push('pk end');\
             if (!once) { once = true; log.push('key cursor', c.key, c.primaryKey, 'value' in c); c.continuePrimaryKey('a', 3); }\
             else { log.push('jumped', c.key, c.primaryKey); }\
           };\
         };");
    assert_eq!(
        got,
        "TypeError|key cursor|a|1|false|DataError|jumped|a|3|prev:3/3,2/2|updated|3|prevunique:c/4,b/2,a/1|\
         next:1/1,2/2,3/3,4/4|nextunique:a/1,b/2,c/4,z/3|multi:x/1,x/4,y/1,y/2"
    );
}

#[test]
fn transactions_abort_and_restore() {
    let got = run("var r = indexedDB.open('abort');\
         r.onupgradeneeded = () => { r.result.createObjectStore('s').put('kept', 1); };\
         r.onsuccess = () => {\
           var db = r.result;\
           var tx = db.transaction('s', 'readwrite');\
           tx.objectStore('s').put('gone', 2);\
           var p = tx.objectStore('s').put('gone', 3);\
           p.onerror = e => log.push('req', e.target.error.name);\
           tx.onabort = () => {\
             log.push('abort', String(tx.error));\
             db.transaction('s').objectStore('s').getAllKeys().onsuccess = e => log.push('keys', e.target.result.join(','));\
           };\
           tx.abort();\
           t(() => tx.abort());\
           var tx2 = db.transaction('s', 'readwrite');\
           tx2.objectStore('s').put('x', 5).onsuccess = () => { throw new Error('boom'); };\
           tx2.onabort = () => log.push('thrown', tx2.error.name);\
         };");
    assert_eq!(got, "InvalidStateError|req|AbortError|abort|null|thrown|AbortError|keys|1");
}

#[test]
fn version_change_between_connections() {
    let got = run("var a = indexedDB.open('vc', 1);\
         a.onsuccess = () => {\
           var db1 = a.result;\
           db1.onversionchange = e => { log.push('versionchange', e.oldVersion, e.newVersion); db1.close(); };\
           var b = indexedDB.open('vc', 3);\
           b.onblocked = () => log.push('blocked');\
           b.onupgradeneeded = e => log.push('upgrade', e.oldVersion, e.newVersion);\
           b.onsuccess = () => {\
             log.push('opened', b.result.version);\
             var low = indexedDB.open('vc', 2);\
             low.onerror = e => {\
               log.push('lower', low.error.name);\
               e.preventDefault();\
               b.result.close();\
               var d = indexedDB.deleteDatabase('vc');\
               d.onsuccess = e => log.push('deleted', e.oldVersion, String(e.newVersion));\
             };\
           };\
         };");
    assert_eq!(got, "versionchange|1|3|upgrade|1|3|opened|3|lower|VersionError|deleted|3|null");
}

#[test]
fn aborted_upgrade_reverts_the_connection() {
    let got = run("var r = indexedDB.open('revert', 5);\
         r.onupgradeneeded = () => {\
           var db = r.result;\
           db.createObjectStore('s');\
           r.transaction.abort();\
           log.push(db.version, db.objectStoreNames.length);\
         };\
         r.onerror = e => {\
           log.push('error', r.error.name, String(r.result));\
           e.preventDefault();\
           indexedDB.databases().then(l => log.push('dbs', l.filter(d => d.name === 'revert').length));\
         };");
    assert_eq!(got, "0|0|error|AbortError|undefined|dbs|0");
}

#[test]
fn keys_and_ranges() {
    let got = run("log.push(indexedDB.cmp(1, 2), indexedDB.cmp('a', 1), indexedDB.cmp([1], 'z'), indexedDB.cmp(new Date(5), 5));\
         log.push(indexedDB.cmp(new Uint8Array([1]), 'a'), indexedDB.cmp([1, 2], [1, 2]));\
         t(() => indexedDB.cmp(NaN, 1));\
         t(() => indexedDB.cmp({}, 1));\
         t(() => indexedDB.cmp(true, 1));\
         var r = IDBKeyRange.bound(1, 5, true, false);\
         log.push(r.lower, r.upper, r.lowerOpen, r.upperOpen, r.includes(1), r.includes(5), r.includes(3));\
         log.push(IDBKeyRange.only('x').includes('x'), String(IDBKeyRange.lowerBound(3).upper), IDBKeyRange.upperBound(3, true).includes(3));\
         t(() => IDBKeyRange.bound(5, 1));\
         t(() => IDBKeyRange.bound(1, 1, true));\
         t(() => indexedDB.open('x', 0));\
         t(() => new IDBKeyRange());");
    assert_eq!(
        got,
        "-1|1|1|1|1|0|DataError|DataError|DataError|1|5|true|false|false|true|true|\
         true|undefined|false|DataError|DataError|TypeError|TypeError"
    );
}

#[test]
fn opaque_origins_have_no_databases() {
    let got = run_at("data:text/html,x", "t(() => indexedDB.open('x'));");
    assert_eq!(got, "SecurityError");
}
