//! WebIDL legacy [[Set]] ignores virtual named properties, not indexed ones.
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
    fn nested_browsing(&self) -> bool {
        true
    }
    fn fetch_sync(
        &self,
        request: bb_webapi::net::HttpRequest,
    ) -> Result<bb_webapi::net::HttpResponse, String> {
        Ok(bb_webapi::net::HttpResponse {
            url: request.url,
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), "text/html".into())],
            body: b"<!doctype html><p id=named>frame</p>".to_vec(),
            body_error: None,
            timing: None,
        })
    }
}

fn evaluate(window: &mut Window, script: &str) {
    let result = window.vm.run_script(script);
    if let Err(error) = &result {
        panic!("{}", window.vm.describe(error));
    }
    assert!(matches!(result, Ok(Value::Bool(true))), "{result:?}");
}

fn check(script: &str) {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    evaluate(&mut window, script);
}

#[test]
fn inherited_named_collection_properties_allow_receiver_own_properties() {
    check(
        r#"
        var root=document.createElement('div');
        root.innerHTML='<p id=named></p>';
        var collection=root.children, child=root.firstChild, object=Object.create(collection);
        object.named='own';
        var assigned=object.named==='own' && Object.hasOwn(object,'named') && collection.named===child;
        var reflected=Reflect.set(collection,'named','reflected',object);
        assigned && reflected && object.named==='reflected' && collection.named===child
    "#,
    );
}

#[test]
fn inherited_indexed_properties_remain_readonly_and_direct_named_writes_fail() {
    check(
        r#"
        var root=document.createElement('div');
        root.innerHTML='<p id=named></p>';
        var collection=root.children, child=root.firstChild, object=Object.create(collection);
        !Reflect.set(collection,'0','indexed',object) && !Object.hasOwn(object,'0') &&
          object[0]===child && !Reflect.set(collection,'named','direct') &&
          collection.named===child
    "#,
    );
}

#[test]
fn inherited_named_node_map_and_storage_names_do_not_invoke_parent_setters() {
    check(
        r#"
        var element=document.createElement('div');element.setAttribute('named','attribute');
        var map=element.attributes, object=Object.create(map);
        object.named='own';
        localStorage.setItem('named','stored');
        var storageChild=Object.create(localStorage);storageChild.named='own-storage';
        var datasetElement=document.createElement('div');datasetElement.dataset.named='dataset';
        var datasetChild=Object.create(datasetElement.dataset);datasetChild.named='own-dataset';
        object.named==='own' && map.named===element.getAttributeNode('named') &&
          storageChild.named==='own-storage' && localStorage.getItem('named')==='stored' &&
          datasetChild.named==='own-dataset' && datasetElement.dataset.named==='dataset'
    "#,
    );
}

#[test]
fn real_prototype_descriptors_and_setters_still_apply() {
    check(
        r#"
        var root=document.createElement('div');
        var collection=root.children, object=Object.create(collection), receiver;
        Object.defineProperty(collection,'named',{set(value){receiver=this;this.result=value},configurable:true});
        root.innerHTML='<p id=named></p>';
        object.named='setter';
        var usedSetter=receiver===object && object.result==='setter' && !Object.hasOwn(object,'named');
        Object.defineProperty(collection,'named',{value:'locked',writable:false,configurable:true});
        usedSetter && !Reflect.set(collection,'named','blocked',object) && object.named==='locked'
    "#,
    );
}

#[test]
fn foreign_collection_prototypes_resolve_the_owning_realm() {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><iframe id=child src='/child'></iframe>");
    window.settle_frames();
    evaluate(
        &mut window,
        r#"
        var child=document.getElementById('child').contentWindow;
        var collection=child.document.body.children, element=collection.named;
        var object=Object.create(collection);object.named='own';
        object.named==='own' && collection.named===element && element.id==='named' &&
          !Reflect.set(collection,'0','indexed',object) && object[0]===element
    "#,
    );
}

#[test]
fn cross_origin_windows_keep_their_security_checks_during_assignment() {
    let mut window = Window::new(Url::parse("https://example.test/").unwrap(), Rc::new(Offline));
    window.load_html("<!doctype html><iframe id=child src='https://other.test/child'></iframe>");
    window.settle_frames();
    evaluate(
        &mut window,
        r#"
        var child=document.getElementById('child').contentWindow;
        var object=Object.create(child), direct=false, inherited=false;
        try{Reflect.set(child,'document','blocked')}catch(error){direct=error.name==='SecurityError'}
        try{Reflect.set(object,'document','blocked')}catch(error){inherited=error.name==='SecurityError'}
        direct && inherited && !Object.hasOwn(object,'document')
    "#,
    );
}
