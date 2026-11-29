//! Fetch Headers: live WebIDL iteration and observable HeadersInit conversion.
use std::rc::Rc;

use bb_js::Value;
use bb_url::Url;
use bb_webapi::{Embedder, Window};

struct Offline;
impl Embedder for Offline {
    fn fetch_script(&self, _: &Url) -> Result<String, String> {
        Err("offline".into())
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
}

fn check(source: &str) {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    let result = window.vm.run_script(source);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

#[test]
fn iterators_observe_live_sorted_entries_and_stay_exhausted() {
    check(
        r#"
        var h=new Headers([['b','one'],['set-cookie','first'],['set-cookie','second']]);
        var iterator=h.entries(), first=iterator.next().value;
        h.set('set-cookie','replacement');
        var second=iterator.next().value;
        h.append('z','last');
        var third=iterator.next().value, done=iterator.next().done;
        h.append('zz','too late');
        first.join(':')==='b:one' && second.join(':')==='set-cookie:replacement' &&
          third.join(':')==='z:last' && done && iterator.next().done
    "#,
    );
}

#[test]
fn foreach_recomputes_pairs_after_callbacks_change_the_list() {
    check(
        r#"
        var h=new Headers([['a','one'],['b','two']]), seen=[], changed=false;
        h.forEach(function(value,key,headers){
          seen.push(key+':'+value);
          if(!changed){changed=true;headers.set('0','prepended');headers.set('b','updated')}
        });
        seen.join(',')==='a:one,a:one,b:updated'
    "#,
    );
}

#[test]
fn header_iterators_have_webidl_prototypes_and_receiver_branding() {
    check(
        r#"
        var iterator=new Headers().keys(), prototype=Object.getPrototypeOf(iterator);
        var iteratorParent=Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]()));
        var descriptor=Object.getOwnPropertyDescriptor(prototype,'next'), branded=false;
        try{prototype.next.call({})}catch(error){branded=error instanceof TypeError}
        var checks=[Object.getPrototypeOf(prototype)===iteratorParent, descriptor.enumerable,
          descriptor.writable, descriptor.configurable, prototype.next.length===0,
          Object.prototype.toString.call(iterator)==='[object Headers Iterator]',
          iterator[Symbol.iterator]()===iterator, branded];
        if(!checks.every(Boolean))throw new Error(checks.join(','));
        true
    "#,
    );
}

#[test]
fn headersinit_honors_custom_iterators_and_iterable_pairs() {
    check(
        r#"
        var h=new Headers({'ignored':'original'});
        h[Symbol.iterator]=function*(){yield new Set(['actual','value'])};
        var copied=new Headers(h);
        copied.get('actual')==='value' && !copied.has('ignored')
    "#,
    );
}

#[test]
fn record_keys_convert_before_value_get_and_nonenumerable_symbols_are_visited() {
    check(
        r#"
        var reads=0, threw=false, descriptions=[];
        var record={'a':'ok',get '\uFFFF'(){reads++;return 'invalid'}};
        try{new Headers(record)}catch(error){threw=error instanceof TypeError}
        var symbol=Symbol(), other={a:'value'};
        Object.defineProperty(other,symbol,{value:'invisible'});
        var proxy=new Proxy(other,{getOwnPropertyDescriptor:function(target,key){
          descriptions.push(key);return Reflect.getOwnPropertyDescriptor(target,key)
        }});
        var h=new Headers(proxy);
        var enumerable=Symbol(), symbolGet=false, symbolThrew=false;
        var third={};
        Object.defineProperty(third,enumerable,{enumerable:true,get:function(){symbolGet=true;return 'bad'}});
        try{new Headers(third)}catch(error){symbolThrew=error instanceof TypeError}
        threw && reads===0 && descriptions.length===2 && descriptions[1]===symbol &&
          h.get('a')==='value' && symbolThrew && !symbolGet
    "#,
    );
}

#[test]
fn headersinit_finishes_conversion_before_syntax_validation_and_closes_on_conversion_error() {
    check(
        r#"
        var read=false, threw=false, innerClosed=false, outerClosed=false, conversionThrew=false;
        try{new Headers({'bad\nname':'value',get good(){read=true;return 'value'}})}
        catch(error){threw=error instanceof TypeError}
        function* pairs(){
          try{yield (function*(){try{yield '\uFFFF';yield 'value'}finally{innerClosed=true}})()}
          finally{outerClosed=true}
        }
        try{new Headers(pairs())}catch(error){conversionThrew=error instanceof TypeError}
        read && threw && conversionThrew && innerClosed && outerClosed
    "#,
    );
}
