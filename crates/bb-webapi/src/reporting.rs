//! The Reporting API (https://w3c.github.io/reporting/): reports go to a page's
//! ReportingObservers (§4) and, for those with a destination, to the endpoint of that name its
//! `Reporting-Endpoints` header declares (§3).
use std::rc::Rc;

use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::vm::PropKey;
use bb_js::{JsResult, Value, Vm};
use bb_url::Url;

use crate::class::C;
use crate::host::*;
use crate::idl::{callee_slots, op};

type R = JsResult<Value>;

/// §4.2 how many reports of each type are kept for observers that ask for earlier ones.
const BUFFERED: usize = 100;

/// A member of a report's body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Field {
    Text(String),
    Flag(bool),
    Number(u32),
    Null,
}

/// §2.2 a report.
#[derive(Debug)]
struct Report {
    ty: &'static str,
    url: String,
    body: Vec<(&'static str, Field)>,
    /// When it was made, on the page's clock.
    time: f64,
}

struct Observer {
    obj: ObjRef,
    /// The report types it wants (all, if empty).
    types: Vec<String>,
    buffered: bool,
    queue: Vec<Rc<Report>>,
}

/// A window's (or worker's) reporting state.
#[derive(Default)]
pub struct State {
    /// §3.2 the endpoints its document declared, by name.
    endpoints: Vec<(String, Url)>,
    observers: Vec<Observer>,
    /// The registered observers, in order.
    registered: Vec<usize>,
    /// The report buffer.
    buffer: Vec<Rc<Report>>,
    /// Reports to send, with their endpoints' names.
    outgoing: Vec<(String, Rc<Report>)>,
}

impl State {
    pub(crate) fn set_endpoints(&mut self, endpoints: Vec<(String, Url)>) {
        self.endpoints = endpoints;
    }

    /// The objects it keeps alive: observers that will be called.
    pub(crate) fn trace(&self, out: &mut Vec<ObjRef>) {
        for (i, o) in self.observers.iter().enumerate() {
            if self.registered.contains(&i) || !o.queue.is_empty() {
                out.push(o.obj);
            }
        }
    }

    /// The answer of endpoint `url` was 410 Gone (§3.5.2 "remove endpoint").
    pub(crate) fn remove_endpoint(&mut self, url: &Url) {
        self.endpoints.retain(|(_, u)| u.href() != url.href());
    }
}

/// §3.3 "process reporting endpoints for response": those a response of `url` declares.
pub(crate) fn endpoints(headers: &[(String, String)], url: &Url) -> Vec<(String, Url)> {
    use crate::service_worker::potentially_trustworthy;
    use crate::structured::{dictionary, Item, Member};
    if !potentially_trustworthy(url) {
        return Vec::new();
    }
    let dict = dictionary(headers, "reporting-endpoints").unwrap_or_default();
    dict.into_iter()
        .filter_map(|(name, value)| match value {
            Member::Item(Item::String(s), _) => {
                let endpoint = Url::parse_with_base(&s, Some(url)).ok()?;
                potentially_trustworthy(&endpoint).then_some((name, endpoint))
            }
            _ => None,
        })
        .collect()
}

/// §3.6 "strip URL for use in reports".
pub(crate) fn strip(url: &Url) -> String {
    if !matches!(url.scheme(), "http" | "https") {
        return url.scheme().to_string();
    }
    let mut url = url.clone();
    url.set_hash("");
    url.set_username("");
    url.set_password("");
    url.href()
}

/// §3.4.1 "generate and queue a report" of type `ty` for `h`'s global.
pub(crate) fn queue(
    vm: &mut Vm,
    h: &Host,
    ty: &'static str,
    destination: Option<&str>,
    body: Vec<(&'static str, Field)>,
) {
    let report = Rc::new(Report { ty, url: strip(&h.url.borrow()), body, time: h.now() });
    // §4.2 "notify reporting observers".
    let registered = h.reports.borrow().registered.clone();
    for i in registered {
        add(vm, h, i, &report);
    }
    let send = {
        let mut st = h.reports.borrow_mut();
        st.buffer.push(report.clone());
        if st.buffer.iter().filter(|r| r.ty == ty).count() > BUFFERED {
            if let Some(first) = st.buffer.iter().position(|r| r.ty == ty) {
                st.buffer.remove(first);
            }
        }
        // (§3.5.1: a report no endpoint takes is dropped.)
        let endpoint = destination.filter(|d| st.endpoints.iter().any(|(name, _)| name == d));
        endpoint.is_some_and(|d| {
            st.outgoing.push((d.to_string(), report));
            st.outgoing.len() == 1
        })
    };
    // Reports made in one task are sent together.
    if send {
        let f = bb_js::vm::realm::native(vm, "", 0, |vm, _| {
            let h = host(vm)?;
            send_reports(vm, &h);
            Ok(Value::Undefined)
        });
        h.tasks.borrow_mut().push_back(Task::Call(Value::Object(f), Value::Undefined, Vec::new()));
    }
}

impl Report {
    /// Its part of §2.4 "serialize a list of reports to JSON", at time `now` (`agent`: the user
    /// agent, as JSON).
    fn json(&self, now: f64, agent: &str) -> String {
        let body: Vec<String> = self
            .body
            .iter()
            .map(|(k, v)| {
                let v = match v {
                    Field::Text(t) => json_string(t),
                    Field::Flag(b) => b.to_string(),
                    Field::Number(n) => n.to_string(),
                    Field::Null => "null".into(),
                };
                format!("{}:{v}", json_string(k))
            })
            .collect();
        format!(
            "{{\"age\":{},\"type\":{},\"url\":{},\"user_agent\":{agent},\"body\":{{{}}}}}",
            (now - self.time).max(0.0).round(),
            json_string(self.ty),
            json_string(&self.url),
            body.join(",")
        )
    }
}

/// Queue a report of type `ty` about the response of `url`, which made no document: only for
/// `destination` among its `endpoints`.
pub(crate) fn send_for(
    vm: &mut Vm,
    h: &Host,
    ty: &'static str,
    url: &Url,
    endpoints: &[(String, Url)],
    destination: Option<&str>,
    body: Vec<(&'static str, Field)>,
) {
    let Some((_, to)) = endpoints.iter().find(|(name, _)| Some(name.as_str()) == destination) else { return };
    let report = Report { ty, url: strip(url), body, time: h.now() };
    let agent = json_string(&h.embedder.user_agent());
    let list = format!("[{}]", report.json(h.now(), &agent));
    crate::net::start_report(vm, h, to.clone(), list.into_bytes());
}

/// §3.5.1 "send reports": to each endpoint, its reports as one JSON list.
fn send_reports(vm: &mut Vm, h: &Host) {
    let (reports, endpoints) = {
        let mut st = h.reports.borrow_mut();
        (std::mem::take(&mut st.outgoing), st.endpoints.clone())
    };
    let agent = json_string(&h.embedder.user_agent());
    let now = h.now();
    for (name, url) in endpoints {
        // §2.4 "serialize a list of reports to JSON".
        let list: Vec<String> =
            reports.iter().filter(|(d, _)| *d == name).map(|(_, r)| r.json(now, &agent)).collect();
        if !list.is_empty() {
            crate::net::start_report(vm, h, url, format!("[{}]", list.join(",")).into_bytes());
        }
    }
}

pub(crate) fn json_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// §4.3 "add report to observer" `i`.
fn add(vm: &mut Vm, h: &Host, i: usize, report: &Rc<Report>) {
    let registered = {
        let mut st = h.reports.borrow_mut();
        let Some(o) = st.observers.get_mut(i) else { return };
        if !o.types.is_empty() && !o.types.iter().any(|t| t == report.ty) {
            return;
        }
        o.queue.push(report.clone());
        if o.queue.len() != 1 {
            return;
        }
        // The task is for the observers registered now (this one may not be any more).
        let mut notify = st.registered.clone();
        if !notify.contains(&i) {
            notify.push(i);
        }
        notify
    };
    let notify = registered.into_iter().map(|i| Value::Number(i as f64)).collect();
    let f = bb_js::vm::realm::native_with(vm, "", 0, invoke, false, notify);
    h.tasks.borrow_mut().push_back(Task::Call(Value::Object(f), Value::Undefined, Vec::new()));
}

/// §4.4 "invoke reporting observers" with the list in the function's slots.
fn invoke(vm: &mut Vm, c: NativeCall) -> R {
    let h = host(vm)?;
    for v in callee_slots(vm, c.callee) {
        let Value::Number(i) = v else { continue };
        let taken = {
            let mut st = h.reports.borrow_mut();
            st.observers.get_mut(i as usize).map(|o| (o.obj, std::mem::take(&mut o.queue)))
        };
        let Some((obj, reports)) = taken.filter(|(_, r)| !r.is_empty()) else { continue };
        let list = report_list(vm, &reports)?;
        let callback = vm.host_obj(obj).and_then(|o| o.slots.first().cloned()).unwrap_or_default();
        if let Err(e) = vm.call(&callback, Value::Object(obj), vec![list, Value::Object(obj)]) {
            if vm.terminated {
                return Ok(Value::Undefined);
            }
            crate::events::report_exception(vm, e);
        }
        vm.run_jobs();
    }
    Ok(Value::Undefined)
}

/// Reports as an array of Report dictionaries (§4.1), members in Web IDL's order.
fn report_list(vm: &mut Vm, reports: &[Rc<Report>]) -> R {
    let mut out = Vec::new();
    for r in reports {
        let body = vm.new_object();
        let o = vm.new_object();
        // (Garbage is only collected between the outermost run's instructions, not here.)
        let mut fields: Vec<_> = r.body.iter().collect();
        fields.sort_by_key(|(k, _)| *k);
        for (k, v) in fields {
            let v = match v {
                Field::Text(t) => js(t),
                Field::Flag(b) => Value::Bool(*b),
                Field::Number(n) => Value::Number(f64::from(*n)),
                Field::Null => Value::Null,
            };
            vm.create_data_property(body, PropKey::lit(k), v)?;
        }
        vm.create_data_property(o, PropKey::lit("body"), Value::Object(body))?;
        vm.create_data_property(o, PropKey::lit("type"), js(r.ty))?;
        vm.create_data_property(o, PropKey::lit("url"), js(&r.url))?;
        out.push(Value::Object(o));
    }
    Ok(Value::Object(vm.new_array(out)))
}

/// `new ReportingObserver(callback, options)` (§4.1).
pub fn observer_ctor(vm: &mut Vm, c: NativeCall) -> R {
    let Some(nt) = c.new_target else { return vm.type_error("ReportingObserver requires 'new'") };
    let callback = c.arg(0);
    if !vm.is_callable(&callback) {
        return vm.type_error("ReportingObserver needs a callback");
    }
    let options = c.arg(1);
    if !matches!(options, Value::Undefined | Value::Null | Value::Object(_)) {
        return vm.type_error("ReportingObserver's options must be a dictionary");
    }
    let buffered = dict_get(vm, &options, "buffered")?;
    let buffered = vm.to_boolean(&buffered);
    let types = match dict_get(vm, &options, "types")? {
        Value::Undefined => Vec::new(),
        v => {
            let items = sequence(vm, &v)?;
            items.iter().map(|x| rstr(vm, x)).collect::<JsResult<Vec<String>>>()?
        }
    };
    let h = host(vm)?;
    let proto = match vm.get(nt, &PropKey::lit("prototype"))? {
        Value::Object(p) => p,
        _ => h.proto(C::ReportingObserver),
    };
    let id = h.reports.borrow().observers.len();
    let obj = vm.new_host_object(Some(proto), C::ReportingObserver as u32, id as u64, false);
    if let Some(o) = vm.host_obj_mut(obj) {
        o.slots = vec![callback];
    }
    h.reports.borrow_mut().observers.push(Observer { obj, types, buffered, queue: Vec::new() });
    Ok(Value::Object(obj))
}

fn observer_of(vm: &mut Vm, c: &NativeCall) -> JsResult<(Rc<Host>, usize)> {
    let (_, id) = this_of(vm, &c.this, C::ReportingObserver)?;
    Ok((host(vm)?, id as usize))
}

pub fn setup_observer(vm: &mut Vm, proto: ObjRef) {
    op(vm, proto, "observe", 0, |vm, c| {
        let (h, i) = observer_of(vm, &c)?;
        let earlier = {
            let mut st = h.reports.borrow_mut();
            if !st.registered.contains(&i) {
                st.registered.push(i);
            }
            let wanted = st.observers.get_mut(i).is_some_and(|o| std::mem::take(&mut o.buffered));
            if wanted {
                st.buffer.clone()
            } else {
                Vec::new()
            }
        };
        for r in &earlier {
            add(vm, &h, i, r);
        }
        Ok(Value::Undefined)
    });
    op(vm, proto, "disconnect", 0, |vm, c| {
        let (h, i) = observer_of(vm, &c)?;
        h.reports.borrow_mut().registered.retain(|&r| r != i);
        Ok(Value::Undefined)
    });
    op(vm, proto, "takeRecords", 0, |vm, c| {
        let (h, i) = observer_of(vm, &c)?;
        let taken = h.reports.borrow_mut().observers.get_mut(i).map(|o| std::mem::take(&mut o.queue));
        report_list(vm, &taken.unwrap_or_default())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_in_reports_have_no_secrets() {
        let strip = |u: &str| strip(&Url::parse(u).unwrap());
        assert_eq!(strip("https://user:pw@a.test/p?q#f"), "https://a.test/p?q");
        assert_eq!(strip("data:text/css,secret"), "data");
        assert_eq!(strip("blob:https://a.test/1"), "blob");
    }

    #[test]
    fn endpoints_are_trustworthy_urls() {
        let headers =
            [("Reporting-Endpoints".to_string(), "a=\"/r?x\", b=\"http://b.test/\", c=token".to_string())];
        let of = |u: &str| endpoints(&headers, &Url::parse(u).unwrap());
        let got: Vec<_> = of("https://a.test/page").into_iter().map(|(n, u)| (n, u.href())).collect();
        assert_eq!(got, [("a".to_string(), "https://a.test/r?x".to_string())]);
        assert!(of("http://a.test/page").is_empty());
    }

    #[test]
    fn json_strings_escape() {
        assert_eq!(json_string("a\"\\\n\u{e9}"), "\"a\\\"\\\\\\u000a\u{e9}\"");
    }
}
