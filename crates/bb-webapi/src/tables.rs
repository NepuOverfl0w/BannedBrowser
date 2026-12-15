//! The table API (HTML §4.9): HTMLTableElement's caption, tHead, tFoot, tBodies and rows
//! with their create/delete/insert methods, HTMLTableSectionElement's rows, and
//! HTMLTableRowElement's cells, rowIndex and sectionRowIndex. Insertions and removals go
//! through the DOM's algorithms (`tree.rs`), so mutation records and custom element
//! reactions follow.

use bb_dom::{Document, NodeId};
use bb_js::vm::heap::{NativeCall, ObjRef};
use bb_js::{JsResult, Value, Vm};

use crate::exception::throw;
use crate::host::{host, node_of, with_doc, with_doc_mut, wrap, CollKind, Host, NodeRef, TableColl};
use crate::idl::{attr, op};

type R = JsResult<Value>;

/// The live collections of the table API (computed in `collections.rs`).
pub fn collection_nodes(d: &Document, n: NodeId, which: &TableColl) -> Vec<NodeId> {
    let children =
        |p: NodeId, name: &str| -> Vec<NodeId> { d.children(p).filter(|&c| d.is_html(c, name)).collect() };
    match which {
        // §4.9.1 rows: the thead rows, then those of the table and its tbodies, then the
        // tfoot rows, each in tree order.
        TableColl::Rows => {
            let mut head = Vec::new();
            let mut body = Vec::new();
            let mut foot = Vec::new();
            for c in d.children(n) {
                if d.is_html(c, "tr") {
                    body.push(c);
                } else if d.is_html(c, "thead") {
                    head.extend(children(c, "tr"));
                } else if d.is_html(c, "tbody") {
                    body.extend(children(c, "tr"));
                } else if d.is_html(c, "tfoot") {
                    foot.extend(children(c, "tr"));
                }
            }
            head.into_iter().chain(body).chain(foot).collect()
        }
        TableColl::Bodies => children(n, "tbody"),
        TableColl::SectionRows => children(n, "tr"),
        TableColl::Cells => d.children(n).filter(|&c| d.is_html(c, "td") || d.is_html(c, "th")).collect(),
    }
}

/// WebIDL `long` (§3.2.4.8, not [EnforceRange]).
fn long(vm: &mut Vm, v: &Value) -> JsResult<i64> {
    let n = vm.to_number(v)?;
    if !n.is_finite() {
        return Ok(0);
    }
    let m = n.trunc().rem_euclid(4_294_967_296.0);
    Ok(if m >= 2_147_483_648.0 { (m - 4_294_967_296.0) as i64 } else { m as i64 })
}

/// The element `this` is, if it's an HTML element named `name`.
fn this_el(vm: &mut Vm, c: &NativeCall, name: &str) -> JsResult<(std::rc::Rc<Host>, NodeRef)> {
    let h = host(vm)?;
    let Some(n) = node_of(vm, &c.this) else { return vm.type_error("Illegal invocation") };
    if !with_doc(vm, &h, n.doc, |d| d.is_html(n.id, name))? {
        return vm.type_error("Illegal invocation");
    }
    Ok((h, n))
}

fn first_child(vm: &mut Vm, h: &Host, n: NodeRef, name: &str) -> JsResult<Option<NodeRef>> {
    with_doc(vm, h, n.doc, |d| d.children(n.id).find(|&c| d.is_html(c, name)).map(|c| n.with(c)))
}

fn create(vm: &mut Vm, h: &Host, doc: u32, name: &str) -> JsResult<NodeRef> {
    let id = with_doc_mut(vm, h, doc, |d| d.create_html_element(name))?;
    Ok(NodeRef { doc, id })
}

fn wrap_opt(vm: &mut Vm, h: &Host, n: Option<NodeRef>) -> R {
    match n {
        Some(n) => wrap(vm, h, n),
        None => Ok(Value::Null),
    }
}

fn remove(vm: &mut Vm, h: &Host, n: Option<NodeRef>) -> JsResult<()> {
    if let Some(n) = n {
        crate::tree::remove(vm, h, n, false)?;
    }
    Ok(())
}

/// A setter's argument: null, or an HTML element named `name` (else a TypeError, or for
/// tHead and tFoot a HierarchyRequestError).
fn element_arg(vm: &mut Vm, h: &Host, v: &Value, name: &str, hierarchy: bool) -> JsResult<Option<NodeRef>> {
    if matches!(v, Value::Null) {
        return Ok(None);
    }
    let Some(n) = node_of(vm, v) else { return vm.type_error("not an element") };
    let (ok, section) = with_doc(vm, h, n.doc, |d| {
        (d.is_html(n.id, name), ["thead", "tbody", "tfoot"].iter().any(|t| d.is_html(n.id, t)))
    })?;
    if ok {
        return Ok(Some(n));
    }
    // tHead and tFoot take an HTMLTableSectionElement (another type is a TypeError); one
    // of the wrong kind is a HierarchyRequestError.
    if hierarchy && section {
        return throw(vm, "HierarchyRequestError", &format!("not a {name} element"));
    }
    vm.type_error(&format!("not a {name} element"))
}

fn table_collection(vm: &mut Vm, h: &Host, n: NodeRef, which: TableColl, cache: u8) -> R {
    crate::collections::collection(vm, h, CollKind::Table(n, which), Some((cache, n.pack())))
}

fn rows_of(vm: &mut Vm, h: &Host, n: NodeRef, which: &TableColl) -> JsResult<Vec<NodeRef>> {
    with_doc(vm, h, n.doc, |d| collection_nodes(d, n.id, which).into_iter().map(|x| n.with(x)).collect())
}

/// HTMLTableElement (HTML §4.9.1).
pub fn setup_table(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "caption",
        |vm, c| {
            let (h, n) = this_el(vm, &c, "table")?;
            let cap = first_child(vm, &h, n, "caption")?;
            wrap_opt(vm, &h, cap)
        },
        Some(|vm, c| {
            let (h, n) = this_el(vm, &c, "table")?;
            let new = element_arg(vm, &h, &c.arg(0), "caption", false)?;
            // The first caption child goes; the new one becomes the first child.
            let old = first_child(vm, &h, n, "caption")?;
            remove(vm, &h, old)?;
            if let Some(new) = new {
                let first = with_doc(vm, &h, n.doc, |d| d.first_child(n.id).map(|f| n.with(f)))?;
                crate::tree::pre_insert(vm, &h, new, n, first)?;
            }
            Ok(Value::Undefined)
        }),
    );
    op(vm, proto, "createCaption", 0, |vm, c| {
        let (h, n) = this_el(vm, &c, "table")?;
        if let Some(cap) = first_child(vm, &h, n, "caption")? {
            return wrap(vm, &h, cap);
        }
        let cap = create(vm, &h, n.doc, "caption")?;
        let first = with_doc(vm, &h, n.doc, |d| d.first_child(n.id).map(|f| n.with(f)))?;
        crate::tree::pre_insert(vm, &h, cap, n, first)?;
        wrap(vm, &h, cap)
    });
    op(vm, proto, "deleteCaption", 0, |vm, c| {
        let (h, n) = this_el(vm, &c, "table")?;
        let cap = first_child(vm, &h, n, "caption")?;
        remove(vm, &h, cap)?;
        Ok(Value::Undefined)
    });
    attr(
        vm,
        proto,
        "tHead",
        |vm, c| {
            let (h, n) = this_el(vm, &c, "table")?;
            let t = first_child(vm, &h, n, "thead")?;
            wrap_opt(vm, &h, t)
        },
        Some(|vm, c| {
            let (h, n) = this_el(vm, &c, "table")?;
            let new = element_arg(vm, &h, &c.arg(0), "thead", true)?;
            let old = first_child(vm, &h, n, "thead")?;
            remove(vm, &h, old)?;
            if let Some(new) = new {
                insert_head(vm, &h, n, new)?;
            }
            Ok(Value::Undefined)
        }),
    );
    op(vm, proto, "createTHead", 0, |vm, c| {
        let (h, n) = this_el(vm, &c, "table")?;
        if let Some(t) = first_child(vm, &h, n, "thead")? {
            return wrap(vm, &h, t);
        }
        let t = create(vm, &h, n.doc, "thead")?;
        insert_head(vm, &h, n, t)?;
        wrap(vm, &h, t)
    });
    op(vm, proto, "deleteTHead", 0, |vm, c| {
        let (h, n) = this_el(vm, &c, "table")?;
        let t = first_child(vm, &h, n, "thead")?;
        remove(vm, &h, t)?;
        Ok(Value::Undefined)
    });
    attr(
        vm,
        proto,
        "tFoot",
        |vm, c| {
            let (h, n) = this_el(vm, &c, "table")?;
            let t = first_child(vm, &h, n, "tfoot")?;
            wrap_opt(vm, &h, t)
        },
        Some(|vm, c| {
            let (h, n) = this_el(vm, &c, "table")?;
            let new = element_arg(vm, &h, &c.arg(0), "tfoot", true)?;
            let old = first_child(vm, &h, n, "tfoot")?;
            remove(vm, &h, old)?;
            if let Some(new) = new {
                crate::tree::append(vm, &h, new, n)?;
            }
            Ok(Value::Undefined)
        }),
    );
    op(vm, proto, "createTFoot", 0, |vm, c| {
        let (h, n) = this_el(vm, &c, "table")?;
        if let Some(t) = first_child(vm, &h, n, "tfoot")? {
            return wrap(vm, &h, t);
        }
        let t = create(vm, &h, n.doc, "tfoot")?;
        crate::tree::append(vm, &h, t, n)?;
        wrap(vm, &h, t)
    });
    op(vm, proto, "deleteTFoot", 0, |vm, c| {
        let (h, n) = this_el(vm, &c, "table")?;
        let t = first_child(vm, &h, n, "tfoot")?;
        remove(vm, &h, t)?;
        Ok(Value::Undefined)
    });
    attr(
        vm,
        proto,
        "tBodies",
        |vm, c| {
            let (h, n) = this_el(vm, &c, "table")?;
            table_collection(vm, &h, n, TableColl::Bodies, 10)
        },
        None,
    );
    op(vm, proto, "createTBody", 0, |vm, c| {
        let (h, n) = this_el(vm, &c, "table")?;
        let t = create(vm, &h, n.doc, "tbody")?;
        // After the last tbody child, or at the end.
        let after = with_doc(vm, &h, n.doc, |d| {
            let last = d.children(n.id).filter(|&x| d.is_html(x, "tbody")).last();
            last.map(|l| d.next_sibling(l).map(|s| n.with(s)))
        })?;
        match after {
            Some(next) => crate::tree::pre_insert(vm, &h, t, n, next)?,
            None => crate::tree::append(vm, &h, t, n)?,
        };
        wrap(vm, &h, t)
    });
    attr(
        vm,
        proto,
        "rows",
        |vm, c| {
            let (h, n) = this_el(vm, &c, "table")?;
            table_collection(vm, &h, n, TableColl::Rows, 11)
        },
        None,
    );
    op(vm, proto, "insertRow", 0, |vm, c| {
        let (h, n) = this_el(vm, &c, "table")?;
        let index = if c.arg(0).is_undefined() { -1 } else { long(vm, &c.arg(0))? };
        let rows = rows_of(vm, &h, n, &TableColl::Rows)?;
        if index < -1 || index > rows.len() as i64 {
            return throw(vm, "IndexSizeError", "the index is out of range");
        }
        let tr = create(vm, &h, n.doc, "tr")?;
        if rows.is_empty() {
            match with_doc(vm, &h, n.doc, |d| d.children(n.id).filter(|&x| d.is_html(x, "tbody")).last())? {
                // No rows and no tbody: a new tbody with the row goes at the end.
                None => {
                    let body = create(vm, &h, n.doc, "tbody")?;
                    crate::tree::append(vm, &h, tr, body)?;
                    crate::tree::append(vm, &h, body, n)?;
                }
                Some(body) => {
                    crate::tree::append(vm, &h, tr, n.with(body))?;
                }
            }
        } else if index == -1 || index == rows.len() as i64 {
            let last = rows[rows.len() - 1];
            let parent = with_doc(vm, &h, n.doc, |d| d.parent(last.id))?;
            if let Some(p) = parent {
                crate::tree::append(vm, &h, tr, n.with(p))?;
            }
        } else {
            let at = rows[index as usize];
            let parent = with_doc(vm, &h, n.doc, |d| d.parent(at.id))?;
            if let Some(p) = parent {
                crate::tree::pre_insert(vm, &h, tr, n.with(p), Some(at))?;
            }
        }
        wrap(vm, &h, tr)
    });
    op(vm, proto, "deleteRow", 1, |vm, c| {
        let (h, n) = this_el(vm, &c, "table")?;
        let index = long(vm, &c.arg(0))?;
        let rows = rows_of(vm, &h, n, &TableColl::Rows)?;
        delete_at(vm, &h, &rows, index)
    });
}

/// The deleteRow/deleteCell steps: -1 removes the last (if any); another index outside
/// the list is an IndexSizeError.
fn delete_at(vm: &mut Vm, h: &Host, list: &[NodeRef], index: i64) -> R {
    if index == -1 {
        remove(vm, h, list.last().copied())?;
        return Ok(Value::Undefined);
    }
    if index < 0 || index >= list.len() as i64 {
        return throw(vm, "IndexSizeError", "the index is out of range");
    }
    remove(vm, h, Some(list[index as usize]))?;
    Ok(Value::Undefined)
}

/// tHead's insertion point: before the first child that isn't a caption or colgroup.
fn insert_head(vm: &mut Vm, h: &Host, table: NodeRef, head: NodeRef) -> JsResult<()> {
    let before = with_doc(vm, h, table.doc, |d| {
        d.children(table.id)
            .find(|&x| d.node(x).is_element() && !(d.is_html(x, "caption") || d.is_html(x, "colgroup")))
            .map(|x| table.with(x))
    })?;
    crate::tree::pre_insert(vm, h, head, table, before)?;
    Ok(())
}

/// The insertRow steps of a section, or insertCell of a row: index -1 (or the length)
/// appends; another index outside the list is an IndexSizeError.
fn insert_child(vm: &mut Vm, h: &Host, parent: NodeRef, list: &[NodeRef], index: i64, name: &str) -> R {
    if index < -1 || index > list.len() as i64 {
        return throw(vm, "IndexSizeError", "the index is out of range");
    }
    let el = create(vm, h, parent.doc, name)?;
    if index == -1 || index == list.len() as i64 {
        crate::tree::append(vm, h, el, parent)?;
    } else {
        crate::tree::pre_insert(vm, h, el, parent, Some(list[index as usize]))?;
    }
    wrap(vm, h, el)
}

fn section_this(vm: &mut Vm, c: &NativeCall) -> JsResult<(std::rc::Rc<Host>, NodeRef)> {
    let h = host(vm)?;
    let Some(n) = node_of(vm, &c.this) else { return vm.type_error("Illegal invocation") };
    let ok = with_doc(vm, &h, n.doc, |d| ["thead", "tbody", "tfoot"].iter().any(|t| d.is_html(n.id, t)))?;
    if !ok {
        return vm.type_error("Illegal invocation");
    }
    Ok((h, n))
}

/// HTMLTableSectionElement (HTML §4.9.5).
pub fn setup_section(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "rows",
        |vm, c| {
            let (h, n) = section_this(vm, &c)?;
            table_collection(vm, &h, n, TableColl::SectionRows, 12)
        },
        None,
    );
    op(vm, proto, "insertRow", 0, |vm, c| {
        let (h, n) = section_this(vm, &c)?;
        let index = if c.arg(0).is_undefined() { -1 } else { long(vm, &c.arg(0))? };
        let rows = rows_of(vm, &h, n, &TableColl::SectionRows)?;
        insert_child(vm, &h, n, &rows, index, "tr")
    });
    op(vm, proto, "deleteRow", 1, |vm, c| {
        let (h, n) = section_this(vm, &c)?;
        let index = long(vm, &c.arg(0))?;
        let rows = rows_of(vm, &h, n, &TableColl::SectionRows)?;
        delete_at(vm, &h, &rows, index)
    });
}

/// HTMLTableRowElement (HTML §4.9.8).
pub fn setup_row(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "rowIndex",
        |vm, c| {
            let (h, n) = this_el(vm, &c, "tr")?;
            // Its index in its table's rows (the table is its parent, or its parent's).
            let table = with_doc(vm, &h, n.doc, |d| {
                let p = d.parent(n.id)?;
                if d.is_html(p, "table") {
                    return Some(p);
                }
                let is_section = ["thead", "tbody", "tfoot"].iter().any(|t| d.is_html(p, t));
                let g = d.parent(p)?;
                (is_section && d.is_html(g, "table")).then_some(g)
            })?;
            let Some(table) = table else { return Ok(Value::Number(-1.0)) };
            let rows = rows_of(vm, &h, n.with(table), &TableColl::Rows)?;
            Ok(Value::Number(rows.iter().position(|&r| r == n).map_or(-1.0, |i| i as f64)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "sectionRowIndex",
        |vm, c| {
            let (h, n) = this_el(vm, &c, "tr")?;
            let parent = with_doc(vm, &h, n.doc, |d| d.parent(n.id))?;
            let Some(p) = parent else { return Ok(Value::Number(-1.0)) };
            let which = with_doc(vm, &h, n.doc, |d| {
                if d.is_html(p, "table") {
                    Some(TableColl::Rows)
                } else if ["thead", "tbody", "tfoot"].iter().any(|t| d.is_html(p, t)) {
                    Some(TableColl::SectionRows)
                } else {
                    None
                }
            })?;
            let Some(which) = which else { return Ok(Value::Number(-1.0)) };
            let rows = rows_of(vm, &h, n.with(p), &which)?;
            Ok(Value::Number(rows.iter().position(|&r| r == n).map_or(-1.0, |i| i as f64)))
        },
        None,
    );
    attr(
        vm,
        proto,
        "cells",
        |vm, c| {
            let (h, n) = this_el(vm, &c, "tr")?;
            table_collection(vm, &h, n, TableColl::Cells, 13)
        },
        None,
    );
    op(vm, proto, "insertCell", 0, |vm, c| {
        let (h, n) = this_el(vm, &c, "tr")?;
        let index = if c.arg(0).is_undefined() { -1 } else { long(vm, &c.arg(0))? };
        let cells = rows_of(vm, &h, n, &TableColl::Cells)?;
        insert_child(vm, &h, n, &cells, index, "td")
    });
    op(vm, proto, "deleteCell", 1, |vm, c| {
        let (h, n) = this_el(vm, &c, "tr")?;
        let index = long(vm, &c.arg(0))?;
        let cells = rows_of(vm, &h, n, &TableColl::Cells)?;
        delete_at(vm, &h, &cells, index)
    });
}

/// HTMLTableCellElement.cellIndex (HTML §4.9.11): its index in its parent row's cells, or -1.
pub fn setup_cell(vm: &mut Vm, proto: ObjRef) {
    attr(
        vm,
        proto,
        "cellIndex",
        |vm, c| {
            let h = host(vm)?;
            let Some(n) = node_of(vm, &c.this) else { return vm.type_error("Illegal invocation") };
            let index = with_doc(vm, &h, n.doc, |d| {
                let p = d.parent(n.id).filter(|&p| d.is_html(p, "tr"))?;
                collection_nodes(d, p, &TableColl::Cells).iter().position(|&x| x == n.id)
            })?;
            Ok(Value::Number(index.map_or(-1.0, |i| i as f64)))
        },
        None,
    );
}
